use crate::display_list::{self, DisplayItem, PrintPages, Rect};
use crate::font_usage::FontUsage;
use crate::layout::components::TextOperator;
use crate::style::properties::computed::{IccSpace, PaintColor, PixelLength};
use crate::tagging::TagRecorder;

use lemon_pdf::content::{ColorOperand, Matrix};
use lemon_pdf::object::{ByteString, IndirectReference, Name, TextString};
use lemon_pdf::pagetree::MediaBox;
use lemon_pdf::{DocumentContext, Page, Pt};

pub(crate) mod color_glyph;
mod encoding;
pub(crate) use encoding::GlyphEncoding;
mod font;
pub(crate) mod gradient;
pub(crate) mod text;

use std::collections::HashMap;
use std::io::{BufWriter, Error, Write};

impl From<PixelLength> for Pt {
    fn from(px: PixelLength) -> Pt {
        Pt(f64::from(px.to_px()) * 0.75)
    }
}

/// Tracks the marked content of a text object while it is written.
///
/// In a tagged PDF all content is either tagged or an artifact (PDF/UA). Content that no tag
/// covers (text hidden from the structure with `aria-hidden`, for instance) is wrapped in an
/// implicit `/Artifact` marked-content sequence.
#[derive(Default)]
struct MarkedContent {
    /// For every open marked-content sequence, whether it was written (tags are dropped when
    /// the PDF is not tagged).
    stack: Vec<bool>,
    implicit_artifact: bool,
}

impl MarkedContent {
    /// Called before content is painted: opens an implicit artifact if no marked content
    /// covers the content.
    fn before_content(&mut self, page: &mut PageContext, tagged: bool) -> Result<(), Error> {
        if tagged && self.stack.is_empty() && !self.implicit_artifact {
            page.content.begin_artifact(None)?;
            self.implicit_artifact = true;
        }
        Ok(())
    }

    /// Called before an explicit marked-content sequence starts at the top level.
    fn close_implicit_artifact(&mut self, page: &mut PageContext) -> Result<(), Error> {
        if self.stack.is_empty() && self.implicit_artifact {
            page.content.end_marked_content()?;
            self.implicit_artifact = false;
        }
        Ok(())
    }

    fn end(&mut self, page: &mut PageContext) -> Result<(), Error> {
        if self.stack.pop() == Some(true) {
            page.content.end_marked_content()?;
        }
        Ok(())
    }

    /// Closes everything that is still open at the end of the text object.
    fn finish(mut self, page: &mut PageContext) -> Result<(), Error> {
        while !self.stack.is_empty() {
            self.end(page)?;
        }
        self.close_implicit_artifact(page)
    }
}

type PageContext<'a, 'doc> = lemon_pdf::content::PageContext<'a, 'doc>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum EmbeddedKey {
    Image(*const crate::image::LoadedImage),
    Subscene(*const display_list::Subscene),
    Mask(*const display_list::DrawingMask, u32),
}

enum Embedded {
    Raster(IndirectReference<lemon_pdf::image::ImageXObject>),
    Form(lemon_pdf::form::FormReference),
}

type EmbeddedObjects = HashMap<EmbeddedKey, Embedded>;

fn pdf_line_cap(cap: usvg::LineCap) -> lemon_pdf::graphics_state::LineCap {
    use lemon_pdf::graphics_state::LineCap;
    match cap {
        usvg::LineCap::Butt => LineCap::Butt,
        usvg::LineCap::Round => LineCap::Round,
        usvg::LineCap::Square => LineCap::ProjectingSquare,
    }
}

fn pdf_line_join(join: usvg::LineJoin) -> lemon_pdf::graphics_state::LineJoin {
    use lemon_pdf::graphics_state::LineJoin;
    match join {
        usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => LineJoin::Miter,
        usvg::LineJoin::Round => LineJoin::Round,
        usvg::LineJoin::Bevel => LineJoin::Bevel,
    }
}

#[derive(Debug, Clone, Default)]
struct SolidPaint {
    fill: Option<PaintColor>,
    stroke: Option<PaintColor>,
    stroke_style: Option<display_list::PathStroke>,
}

/// The opacity (`ca` and `CA`) that is set in the graphics state of the content stream being
/// written, so that an `ExtGState` is only written when it changes. It follows `Push` and `Pop`
/// (`q` and `Q`), which restore the opacity.
#[derive(Debug)]
struct Alpha {
    /// `UNKNOWN` after something that changes the opacity without restoring it.
    fill: f64,
    stroke: f64,
    solid_paint: Option<SolidPaint>,
    transform: [f32; 6],
    saved: Vec<(f64, f64, Option<SolidPaint>, [f32; 6])>,
    tiles: HashMap<
        (*const display_list::Subscene, [u32; 6]),
        IndirectReference<lemon_pdf::pattern::TilingPattern>,
    >,
}

impl Alpha {
    const UNKNOWN: f64 = -1.0;

    fn new(compact: bool) -> Self {
        Alpha {
            fill: 1.0,
            stroke: 1.0,
            solid_paint: compact.then(SolidPaint::default),
            transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            saved: vec![],
            tiles: HashMap::new(),
        }
    }

    fn forget_solid_paint(&mut self) {
        if let Some(paint) = &mut self.solid_paint {
            *paint = SolidPaint::default();
        }
    }

    fn set_ink(
        &mut self,
        context: &mut PageContext<'_, '_>,
        color: PaintColor,
        stroke: bool,
    ) -> Result<(), Error> {
        if let Some(paint) = &mut self.solid_paint {
            let current = if stroke {
                &mut paint.stroke
            } else {
                &mut paint.fill
            };
            if *current == Some(color) {
                return Ok(());
            }
            *current = Some(color);
        }
        set_color(context, color, stroke)
    }

    fn set_path_stroke(
        &mut self,
        context: &mut PageContext<'_, '_>,
        style: &display_list::PathStroke,
    ) -> Result<(), Error> {
        if let Some(paint) = &mut self.solid_paint {
            if paint.stroke_style.as_ref() == Some(style) {
                return Ok(());
            }
            if !style.dashes.is_empty()
                || paint
                    .stroke_style
                    .as_ref()
                    .is_some_and(|previous| !previous.dashes.is_empty())
            {
                let dashes: Vec<_> = style
                    .dashes
                    .iter()
                    .map(|&dash| Pt::from(PixelLength(dash)))
                    .collect();
                context
                    .content
                    .set_dash_pattern(&dashes, PixelLength(style.dash_offset).into())?;
            }
            paint.stroke_style = Some(style.clone());
        } else if !style.dashes.is_empty() {
            let dashes: Vec<_> = style
                .dashes
                .iter()
                .map(|&dash| Pt::from(PixelLength(dash)))
                .collect();
            context
                .content
                .set_dash_pattern(&dashes, PixelLength(style.dash_offset).into())?;
        }
        context.content.set_line_width(style.width.into())?;
        context.content.set_line_cap(pdf_line_cap(style.cap))?;
        context.content.set_line_join(pdf_line_join(style.join))?;
        context
            .content
            .set_miter_limit(f64::from(style.miter_limit))
    }

    /// Forgets the opacity: the next colour or `reset` writes it again.
    fn invalidate(&mut self) {
        self.fill = Self::UNKNOWN;
        self.stroke = Self::UNKNOWN;
    }

    fn push(&mut self) {
        self.saved.push((
            self.fill,
            self.stroke,
            self.solid_paint.clone(),
            self.transform,
        ));
    }

    fn pop(&mut self) {
        if let Some((fill, stroke, solid_paint, transform)) = self.saved.pop() {
            self.fill = fill;
            self.stroke = stroke;
            self.solid_paint = solid_paint;
            self.transform = transform;
        }
    }

    fn set_fill(&mut self, context: &mut PageContext<'_, '_>, alpha: u8) -> Result<(), Error> {
        self.set_opacity(context, f64::from(alpha) / 255.0, false)
    }

    fn set_stroke(&mut self, context: &mut PageContext<'_, '_>, alpha: u8) -> Result<(), Error> {
        self.set_opacity(context, f64::from(alpha) / 255.0, true)
    }

    fn set_opacity(
        &mut self,
        context: &mut PageContext<'_, '_>,
        opacity: f64,
        stroke: bool,
    ) -> Result<(), Error> {
        let current = if stroke {
            &mut self.stroke
        } else {
            &mut self.fill
        };
        if *current != opacity {
            if opacity < 1.0 {
                require_transparency(
                    &context.pdf_context,
                    "a colour with an alpha channel, or `opacity`",
                )?;
            }
            let state = lemon_pdf::graphics_state::ExtGState::new();
            context.apply_ext_gstate(if stroke {
                state.with_stroke_alpha(opacity)
            } else {
                state.with_fill_alpha(opacity)
            })?;
            *current = opacity;
        }
        Ok(())
    }

    /// Makes what is painted next opaque, for the items that do not have a colour of their own
    /// (images, colour glyphs) and must not take the transparency of the colour set before.
    fn reset(&mut self, context: &mut PageContext<'_, '_>) -> Result<(), Error> {
        self.set_fill(context, u8::MAX)?;
        self.set_stroke(context, u8::MAX)
    }
}

/// Linear-light Display P3 to CIE XYZ (D65), and CIE XYZ (D65) to linear-light Rec. 2020 (CSS Color 4).
#[rustfmt::skip]
const P3_TO_XYZ: [[f64; 3]; 3] = [
    [0.486_570_948_6, 0.265_667_693_2, 0.198_217_285_2],
    [0.228_974_564_1, 0.691_738_521_8, 0.079_286_914_1],
    [0.0,             0.045_113_381_9, 1.043_944_368_9],
];
#[rustfmt::skip]
const XYZ_TO_REC2020: [[f64; 3]; 3] = [
    [ 1.716_651_187_97, -0.355_670_783_78, -0.253_366_281_37],
    [-0.666_684_351_83,  1.616_481_236_63,  0.015_768_545_81],
    [ 0.017_639_857_45, -0.042_770_613_26,  0.942_103_121_24],
];

fn multiply(matrix: &[[f64; 3]; 3], vector: [f64; 3]) -> [f64; 3] {
    matrix.map(|row| row.iter().zip(vector).map(|(m, v)| m * v).sum())
}

/// The coordinates of a colour (CIE XYZ, D65) in the Rec. 2020 profile with the gamma 2.4: the linear
/// ones to the power of 1/2.4. A colour that Rec. 2020 cannot hold is clipped, the only clipping here.
pub(crate) fn rec2020_gamma24_components(xyz: [f64; 3]) -> [f64; 3] {
    multiply(&XYZ_TO_REC2020, xyz).map(|linear| linear.clamp(0.0, 1.0).powf(1.0 / 2.4))
}

/// The ICC space of the colours that sRGB cannot hold (Rec. 2020 primaries, gamma 2.4), written once for the
/// document.
pub(crate) fn wide_color_space(
    context: &mut lemon_pdf::content::PageContext<'_, '_>,
) -> Result<lemon_pdf::color_space::IccBasedColorSpace, Error> {
    Ok(context.pdf_context.icc_color_space(
        "rec2020-gamma24",
        lemon_pdf::icc::rec2020_gamma24_profile,
        3,
    )?)
}

/// Bradford adaptation from D65 to D50 (CSS Color 4, "Sample code for color conversions").
#[rustfmt::skip]
const D65_TO_D50: [[f64; 3]; 3] = [
    [ 1.047_929_820_840_548_8,  0.022_946_793_341_019_088, -0.050_192_229_543_135_57],
    [ 0.029_627_815_688_159_344, 0.990_434_484_573_249,    -0.017_073_825_029_385_14],
    [-0.009_243_058_152_591_178, 0.015_055_144_896_577_895,  0.751_874_289_958_000_8],
];
#[rustfmt::skip]
const SRGB_TO_XYZ: [[f64; 3]; 3] = [
    [0.412_390_799_265_959_5, 0.357_584_339_383_878, 0.180_480_788_401_834_3],
    [0.212_639_005_871_510_36, 0.715_168_678_767_756, 0.072_192_315_360_733_7],
    [0.019_330_818_715_591_85, 0.119_194_779_794_626, 0.950_532_152_249_660_7],
];
#[rustfmt::skip]
const A98_TO_XYZ: [[f64; 3]; 3] = [
    [0.576_669_042_910_131_1, 0.185_558_237_906_546_4, 0.188_228_646_234_245_6],
    [0.297_344_975_250_535_9, 0.627_363_566_255_466_3, 0.075_291_458_493_997_8],
    [0.027_031_361_386_412_36, 0.070_688_852_535_827_6, 0.991_337_536_837_639_2],
];
#[rustfmt::skip]
const REC2020_TO_XYZ: [[f64; 3]; 3] = [
    [0.636_958_048_301_291, 0.144_616_903_586_208_4, 0.168_880_975_164_172_1],
    [0.262_700_212_011_267_0, 0.677_998_071_518_871_0, 0.059_301_716_469_861_9],
    [0.0,                     0.028_072_693_049_087_5, 1.060_985_057_710_791_3],
];
/// The colorants of ProPhoto RGB, which is relative to D50 already.
#[rustfmt::skip]
const PROPHOTO_TO_XYZ_D50: [[f64; 3]; 3] = [
    [0.797_766_6, 0.135_181_3, 0.031_347_73],
    [0.288_074_8, 0.711_835_2, 0.000_089_94],
    [0.0,         0.0,         0.825_104_6],
];

/// The ICC space of a colour of `space`: the profile has its primaries and its curve, as CSS Color 4
/// says them, written once for the document.
fn icc_space(
    context: &mut lemon_pdf::content::PageContext<'_, '_>,
    space: IccSpace,
) -> Result<lemon_pdf::color_space::IccBasedColorSpace, Error> {
    use lemon_pdf::icc::{ParametricCurve, rgb_matrix_profile};
    const LINEAR: ParametricCurve = ParametricCurve {
        g: 1.0,
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 0.0,
    };
    let colorants = |to_xyz: &[[f64; 3]; 3], adapt: bool| -> [(f64, f64, f64); 3] {
        [0, 1, 2].map(|column| {
            let xyz = [to_xyz[0][column], to_xyz[1][column], to_xyz[2][column]];
            let [x, y, z] = if adapt {
                multiply(&D65_TO_D50, xyz)
            } else {
                xyz
            };
            (x, y, z)
        })
    };
    let (key, name, to_xyz, adapt, curve) = match space {
        IccSpace::SrgbLinear => ("srgb-linear", "sRGB linear", SRGB_TO_XYZ, true, LINEAR),
        IccSpace::DisplayP3 => (
            "display-p3",
            "Display P3",
            P3_TO_XYZ,
            true,
            ParametricCurve::SRGB,
        ),
        IccSpace::DisplayP3Linear => (
            "display-p3-linear",
            "Display P3 linear",
            P3_TO_XYZ,
            true,
            LINEAR,
        ),
        IccSpace::A98Rgb => (
            "a98-rgb",
            "Adobe RGB (1998)",
            A98_TO_XYZ,
            true,
            ParametricCurve {
                g: 563.0 / 256.0,
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 0.0,
            },
        ),
        IccSpace::ProphotoRgb => (
            "prophoto-rgb",
            "ProPhoto RGB",
            PROPHOTO_TO_XYZ_D50,
            false,
            ParametricCurve {
                g: 1.8,
                a: 1.0,
                b: 0.0,
                c: 1.0 / 16.0,
                d: 16.0 / 512.0,
            },
        ),
        // pure gamma 2.4, as CSS Color 4 says, and the one that an iPhone decodes every Rec. 2020 profile with
        IccSpace::Rec2020 => return wide_color_space(context),
    };
    let [red, green, blue] = colorants(&to_xyz, adapt);
    Ok(context.pdf_context.icc_color_space(
        key,
        || rgb_matrix_profile(name, red, green, blue, curve),
        3,
    )?)
}

/// Makes the fills (or the strokes) of the page use `color`, in the space that CSS wrote it in:
///
/// - sRGB (`rgb()`, `hsl()`, a hex code, a name, `color(srgb …)`) is a device colour; every page and form
///   defines `DefaultRGB` as sRGB, so that it is sRGB in every viewer that honours it ([`set_device_defaults`]);
/// - a colour of `color()` in a space with a profile (Display P3, Adobe RGB, ProPhoto RGB, Rec. 2020, and the
///   linear ones) is in an ICC space of that profile, written once for the document;
/// - every other colour (`lab()`, `lch()`, `xyz`, an `oklab()` or `oklch()` that sRGB cannot hold, a colour
///   that is outside of the space it was written in) is CIELAB (D50): the PDF has no Oklab, so those are
///   converted. A device may show a* and b* only within ±128 (an iPhone scales the range), so a colour
///   beyond is in the Rec. 2020 ICC space if that holds it, else its chroma is reduced to fit.
///
/// The alpha is not set.
fn set_color(
    context: &mut lemon_pdf::content::PageContext<'_, '_>,
    color: PaintColor,
    stroke: bool,
) -> Result<(), Error> {
    let xyz = match color {
        PaintColor::Srgb(color) => {
            let channel = |value: u8| f64::from(value) / f64::from(u8::MAX);
            let (r, g, b) = (
                channel(color.red),
                channel(color.green),
                channel(color.blue),
            );
            return if stroke {
                context.content.set_stroke_color(ColorOperand::Rgb(r, g, b))
            } else {
                context.content.set_fill_color(ColorOperand::Rgb(r, g, b))
            };
        }
        // PDF/A-1 does not allow the profiles of version 4 that the ICC spaces are: the colour is CIELAB
        PaintColor::Icc(_) if pdfa1_active(context.pdf_context) => color.to_xyz().map(f64::from),
        PaintColor::Icc(color) => {
            let space = icc_space(context, color.space)?;
            let space = context.resources.add_color_space(space);
            let components = color
                .components()
                .map(|value| (f64::from(value) * 100_000.0).round() / 100_000.0);
            return if stroke {
                context
                    .content
                    .set_stroke_color(ColorOperand::Space(&space, &components))
            } else {
                context
                    .content
                    .set_fill_color(ColorOperand::Space(&space, &components))
            };
        }
        PaintColor::Xyz(color) => color.components().map(f64::from),
    };
    let [x, y, z] = multiply(&D65_TO_D50, xyz);
    let white = lemon_pdf::color_space::D50_WHITE_POINT;
    let f = |t: f64| {
        if t > 216.0 / 24389.0 {
            t.cbrt()
        } else {
            (24389.0 / 27.0 * t + 16.0) / 116.0
        }
    };
    let (fx, fy, fz) = (f(x / white[0]), f(y / white[1]), f(z / white[2]));
    let (lightness, a, b) = (116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz));
    let round = |value: f64| (value * 10_000.0).round() / 10_000.0;
    let lab = lemon_pdf::color_space::LabColorSpace::d50();
    let limit = lab.0.range.expect("the D50 Lab space has a range")[1].0;
    let (mut a, mut b) = (a, b);
    if a.abs() > limit || b.abs() > limit {
        // A device may show a* and b* only within ±128 (an iPhone scales the range), so a colour beyond is in the
        // ICC space of Rec. 2020 if that holds it and the file allows a profile of version 4, and else its chroma is reduced (the lightness and the hue stay).
        let linear = multiply(&XYZ_TO_REC2020, xyz);
        if context
            .pdf_context
            .allows(lemon_pdf::conformance::Feature::IccProfileV4)
            && linear.iter().all(|v| (-0.000_5..=1.000_5).contains(v))
        {
            let space = wide_color_space(context)?;
            let space = context.resources.add_color_space(space);
            let components = rec2020_gamma24_components(xyz)
                .map(|value| (value * 100_000.0).round() / 100_000.0);
            return if stroke {
                context
                    .content
                    .set_stroke_color(ColorOperand::Space(&space, &components))
            } else {
                context
                    .content
                    .set_fill_color(ColorOperand::Space(&space, &components))
            };
        }
        let scale = limit / a.abs().max(b.abs());
        (a, b) = (a * scale, b * scale);
    }
    let name = context.resources.add_color_space(lab);
    let lightness = round(lightness.clamp(0.0, 100.0));
    if stroke {
        context
            .content
            .set_stroke_color(ColorOperand::Space(&name, &[lightness, round(a), round(b)]))
    } else {
        context
            .content
            .set_fill_color(ColorOperand::Space(&name, &[lightness, round(a), round(b)]))
    }
}

/// Defines what a device colour means in the resources of the page or form `context` (`DefaultRGB`):
/// sRGB. A form has resources of its own, which the page's do not reach, so every form and pattern
/// has to call this before it paints.
pub(crate) fn set_device_defaults(
    context: &mut lemon_pdf::content::PageContext<'_, '_>,
) -> Result<(), Error> {
    let srgb = context
        .pdf_context
        .icc_color_space("srgb", lemon_pdf::icc::srgb_profile, 3)?;
    context
        .resources
        .set_default_color_space(lemon_pdf::color_space::DefaultColorSpace::Rgb, srgb);
    Ok(())
}

/// Makes the fills of the page use `color`, see [`set_color`].
pub(crate) fn set_fill_color(
    context: &mut lemon_pdf::content::PageContext<'_, '_>,
    color: PaintColor,
) -> Result<(), Error> {
    set_color(context, color, false)
}

/// Paints the items of a display list. The coordinates of the items are in pixels from the top
/// left corner of a page that is `page_height` high.
#[allow(clippy::too_many_arguments)]
fn paint_items(
    page_context: &mut PageContext<'_, '_>,
    display_list: &display_list::Drawing,
    page_height: PixelLength,
    font_map: &HashMap<crate::layout::text::font::FontName, font::EmbeddedFont>,
    usage: &FontUsage,
    images: &EmbeddedObjects,
    color_glyphs: &std::cell::RefCell<color_glyph::ColorGlyphs>,
    tagged: bool,
    recorder: &mut Option<TagRecorder>,
    page_index: usize,
) -> Result<(), Error> {
    let items: Vec<&DisplayItem> = display_list.items().collect();
    paint_slice(
        page_context,
        &items,
        page_height,
        font_map,
        usage,
        images,
        color_glyphs,
        tagged,
        recorder,
        page_index,
        false,
    )
}

/// Paints items. The ones between a `BeginGroup` and its `EndGroup` are painted into a form that
/// is a transparency group, which is drawn with the opacity of the group.
#[allow(clippy::too_many_arguments)]
fn paint_slice(
    page_context: &mut PageContext<'_, '_>,
    items: &[&DisplayItem],
    page_height: PixelLength,
    font_map: &HashMap<crate::layout::text::font::FontName, font::EmbeddedFont>,
    usage: &FontUsage,
    images: &EmbeddedObjects,
    color_glyphs: &std::cell::RefCell<color_glyph::ColorGlyphs>,
    tagged: bool,
    recorder: &mut Option<TagRecorder>,
    page_index: usize,
    compact: bool,
) -> Result<(), Error> {
    let mut alpha = Alpha::new(compact);
    let mut remaining = items.iter().copied();
    while let Some(item) = remaining.next() {
        match item {
            DisplayItem::BeginGroup {
                opacity,
                bbox,
                blend,
                mask,
                flat,
            } => {
                let (opacity, bbox, blend) = (*opacity, *bbox, *blend);
                // the items of the group, up to the `EndGroup` that belongs to it
                let mut inner = vec![];
                let mut depth = 1;
                for next in remaining.by_ref() {
                    match next {
                        DisplayItem::BeginGroup { .. } => depth += 1,
                        DisplayItem::EndGroup => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    inner.push(next);
                }
                // an invisible group paints nothing
                if opacity <= 0.0 || inner.is_empty() {
                    continue;
                }
                let soft_mask = if let Some(mask) = mask {
                    let key = EmbeddedKey::Mask(
                        std::sync::Arc::as_ptr(mask),
                        page_height.to_px().to_bits(),
                    );
                    let Some(Embedded::Form(form)) = images.get(&key) else {
                        continue;
                    };
                    use lemon_pdf::graphics_state::SoftMask;
                    Some(if mask.luminance {
                        SoftMask::luminosity(*form)
                    } else {
                        SoftMask::alpha(*form)
                    })
                } else {
                    None
                };
                require_transparency(
                    &page_context.pdf_context,
                    if soft_mask.is_some() {
                        "an SVG mask"
                    } else if blend != crate::style::properties::specified::BlendMode::Normal {
                        "an SVG blend mode"
                    } else {
                        "`opacity` on an element"
                    },
                )?;
                if *flat {
                    alpha.reset(page_context)?;
                    page_context.content.save_graphics_state()?;
                    if let Some(mask) = soft_mask {
                        page_context.apply_ext_gstate(
                            lemon_pdf::graphics_state::ExtGState::new().with_soft_mask(mask),
                        )?;
                    }
                    paint_slice(
                        page_context,
                        &inner,
                        page_height,
                        font_map,
                        usage,
                        images,
                        color_glyphs,
                        tagged,
                        recorder,
                        page_index,
                        compact,
                    )?;
                    page_context.content.restore_graphics_state()?;
                    continue;
                }
                let area = [
                    Pt::from(bbox.x),
                    Pt::from(page_height - bbox.y - bbox.height),
                    Pt::from(bbox.x + bbox.width),
                    Pt::from(page_height - bbox.y),
                ];
                let form = page_context.pdf_context.write_form(
                    area,
                    Some(lemon_pdf::form::TransparencyGroup::new(
                        lemon_pdf::image::ColorSpace::DeviceRGB,
                    )),
                    |form| {
                        set_device_defaults(form)?;
                        // Content of a form is not part of the structure of the page: it is
                        // not tagged.
                        paint_slice(
                            form,
                            &inner,
                            page_height,
                            font_map,
                            usage,
                            images,
                            color_glyphs,
                            false,
                            &mut None,
                            page_index,
                            compact,
                        )
                    },
                )?;
                let key = page_context.resources.add_xobject(form);
                alpha.push();
                page_context.content.save_graphics_state()?;
                page_context.content.begin_artifact(None)?;
                // the opacity is of the group as a whole; the group itself starts out opaque
                let opacity = f64::from(opacity);
                let mut state = lemon_pdf::graphics_state::ExtGState::new()
                    .with_fill_alpha(opacity)
                    .with_stroke_alpha(opacity)
                    .with_blend_mode(gradient::blend_mode(blend));
                if let Some(mask) = soft_mask {
                    state = state.with_soft_mask(mask);
                }
                page_context.apply_ext_gstate(state)?;
                page_context.content.paint_xobject(&key)?;
                page_context.content.end_marked_content()?;
                page_context.content.restore_graphics_state()?;
                alpha.pop();
            }
            // consumed by the `BeginGroup` that it belongs to
            DisplayItem::EndGroup => {}
            _ => paint_item(
                page_context,
                item,
                &mut alpha,
                page_height,
                font_map,
                usage,
                images,
                color_glyphs,
                tagged,
                recorder,
                page_index,
            )?,
        }
    }
    Ok(())
}

/// Paints an item that is not a group.
#[allow(clippy::too_many_arguments)]
fn paint_item(
    page_context: &mut PageContext<'_, '_>,
    item: &DisplayItem,
    alpha: &mut Alpha,
    page_height: PixelLength,
    font_map: &HashMap<crate::layout::text::font::FontName, font::EmbeddedFont>,
    usage: &FontUsage,
    images: &EmbeddedObjects,
    color_glyphs: &std::cell::RefCell<color_glyph::ColorGlyphs>,
    tagged: bool,
    recorder: &mut Option<TagRecorder>,
    page_index: usize,
) -> Result<(), Error> {
    {
        match item {
            // handled by `paint_slice`
            DisplayItem::BeginGroup { .. } | DisplayItem::EndGroup => {}
            DisplayItem::Push => {
                alpha.push();
                page_context.content.save_graphics_state()?
            }
            DisplayItem::Pop => {
                alpha.pop();
                page_context.content.restore_graphics_state()?
            }
            &DisplayItem::Transform(matrix) => {
                // the matrix is in pixels with y down, from the top left corner of the page: bring
                // it to the points and the y axis of the PDF
                use crate::style::properties::transform::multiply;
                let h = page_height.to_px();
                let to_pdf = [0.75, 0.0, 0.0, -0.75, 0.0, 0.75 * h];
                let from_pdf = [1.0 / 0.75, 0.0, 0.0, -1.0 / 0.75, 0.0, h];
                let m = multiply(multiply(to_pdf, matrix), from_pdf);
                alpha.transform = multiply(alpha.transform, m);
                page_context
                    .content
                    .concatenate_matrix(lemon_pdf::Matrix::new(
                        f64::from(m[0]),
                        f64::from(m[1]),
                        f64::from(m[2]),
                        f64::from(m[3]),
                        f64::from(m[4]),
                        f64::from(m[5]),
                    ))?;
            }
            DisplayItem::Translate(x, y) => {
                let x = *x;
                let y = -*y;
                let tx = Pt::from(x).0;
                let ty = Pt::from(y).0;
                alpha.transform = crate::style::properties::transform::multiply(
                    alpha.transform,
                    [1.0, 0.0, 0.0, 1.0, tx as f32, ty as f32],
                );
                page_context
                    .content
                    .concatenate_matrix(lemon_pdf::Matrix::new(
                        1.0,
                        0.0,
                        0.0,
                        1.0,
                        Pt::from(x).0,
                        Pt::from(y).0,
                    ))?;
            }
            &DisplayItem::Color(color) => {
                alpha.set_ink(page_context, color, false)?;
                alpha.set_fill(page_context, color.alpha())?;
            }
            &DisplayItem::StrokeColor(color) => {
                alpha.set_ink(page_context, color, true)?;
                alpha.set_stroke(page_context, color.alpha())?;
            }
            &DisplayItem::LineString {
                ref points,
                line_width,
            } => {
                let mut point_iter = points.iter().map(|&crate::display_list::Point { x, y }| {
                    let x = Pt::from(x);
                    let y = Pt::from(page_height - y);
                    (x, y)
                });

                if let Some((x, y)) = point_iter.next() {
                    page_context.content.begin_artifact(None)?;
                    page_context.content.move_to(x, y)?
                } else {
                    return Ok(());
                }

                for (x, y) in point_iter {
                    page_context.content.line_to(x, y)?
                }

                if let Some(paint) = &mut alpha.solid_paint {
                    paint.stroke_style = None;
                }
                page_context.content.set_line_width(line_width.into())?;
                page_context.content.stroke_path()?;
                page_context.content.end_marked_content()?;
            }
            DisplayItem::StrokePath { path, style } => {
                page_context.content.begin_artifact(None)?;
                let scoped = alpha.solid_paint.is_none();
                if scoped {
                    page_context.content.save_graphics_state()?;
                }
                alpha.set_path_stroke(page_context, style)?;
                emit_path(page_context, path, page_height)?;
                page_context.content.stroke_path()?;
                if scoped {
                    page_context.content.restore_graphics_state()?;
                }
                page_context.content.end_marked_content()?;
            }
            DisplayItem::FillPath { path, even_odd } => {
                page_context.content.begin_artifact(None)?;
                emit_path(page_context, path, page_height)?;
                let rule = if *even_odd {
                    lemon_pdf::graphics_state::FillRule::EvenOdd
                } else {
                    lemon_pdf::graphics_state::FillRule::NonZero
                };
                page_context.content.fill_path_with_rule(rule)?;
                page_context.content.end_marked_content()?;
            }
            &DisplayItem::PathPaint {
                color,
                opacity,
                stroke,
            } => {
                if opacity < 1.0 {
                    require_transparency(&page_context.pdf_context, "an SVG with opacity")?;
                }
                alpha.set_ink(page_context, color, stroke)?;
                alpha.set_opacity(page_context, f64::from(opacity), stroke)?;
            }
            DisplayItem::GouraudMesh(mesh) => {
                alpha.reset(page_context)?;
                paint_gouraud_mesh(page_context, mesh, page_height)?;
            }
            DisplayItem::VectorText(span) => {
                page_context.content.save_graphics_state()?;
                alpha.push();
                paint_vector_text(
                    page_context,
                    span,
                    alpha,
                    page_height,
                    font_map,
                    color_glyphs,
                )?;
                alpha.pop();
                page_context.content.restore_graphics_state()?;
            }
            DisplayItem::ColorGlyph(item) => {
                alpha.reset(page_context)?;
                page_context.content.begin_artifact(None)?;
                color_glyphs.borrow_mut().paint_at(
                    page_context,
                    &item.font,
                    item.glyph,
                    item.color,
                    (
                        Pt::from(item.origin.x),
                        Pt::from(page_height - item.origin.y),
                    ),
                    Pt::from(item.size),
                )?;
                page_context.content.end_marked_content()?;
            }
            DisplayItem::Gradient(resolved) => {
                alpha.reset(page_context)?;
                gradient::paint(page_context, resolved, page_height)?;
                // a gradient without a clip leaves its opacity set
                alpha.invalidate();
                alpha.forget_solid_paint();
            }
            DisplayItem::Image { rect, image } => {
                let Some(embedded) = images.get(&EmbeddedKey::Image(std::sync::Arc::as_ptr(image)))
                else {
                    return Ok(());
                };
                alpha.reset(page_context)?;
                page_context.content.begin_artifact(None)?;
                match *embedded {
                    Embedded::Raster(reference) => {
                        let key = page_context.resources.add_xobject(reference);
                        page_context.content.save_graphics_state()?;
                        page_context
                            .content
                            .concatenate_matrix(lemon_pdf::Matrix::new(
                                Pt::from(rect.width).0,
                                0.0,
                                0.0,
                                Pt::from(rect.height).0,
                                Pt::from(rect.x).0,
                                Pt::from(page_height - rect.y - rect.height).0,
                            ))?;
                        page_context.content.paint_xobject(&key)?;
                        page_context.content.restore_graphics_state()?;
                    }
                    Embedded::Form(_) => unreachable!("an image item is a raster image"),
                }
                page_context.content.end_marked_content()?;
            }
            DisplayItem::DrawSubscene {
                scene,
                transform,
                clip,
            } => {
                let key = EmbeddedKey::Subscene(std::sync::Arc::as_ptr(scene));
                let Some(Embedded::Form(form)) = images.get(&key) else {
                    return Ok(());
                };
                alpha.reset(page_context)?;
                page_context.content.begin_artifact(None)?;
                page_context.content.save_graphics_state()?;
                page_context.content.rect(
                    Pt::from(clip.x),
                    Pt::from(page_height - clip.y - clip.height),
                    Pt::from(clip.width),
                    Pt::from(clip.height),
                )?;
                page_context
                    .content
                    .clip(lemon_pdf::graphics_state::FillRule::NonZero)?;
                page_context.content.end_path()?;
                // Both the Form and page are in points with y up. The source transform uses CSS pixels with y down.
                let [a, b, c, d, e, f] = transform.map(f64::from);
                let h = f64::from(scene.height.to_px());
                // Two-decimal scales can leave part of the placement clip uncovered.
                page_context.content.concatenate_matrix(Matrix::new(
                    a,
                    -b,
                    -c,
                    d,
                    0.75 * (e + c * h),
                    0.75 * (f64::from(page_height.to_px()) - f - d * h),
                ))?;
                let name = page_context.resources.add_xobject(*form);
                page_context.content.paint_xobject(&name)?;
                page_context.content.restore_graphics_state()?;
                page_context.content.end_marked_content()?;
            }
            DisplayItem::TilePattern {
                tile,
                bounds,
                opacity,
            } => {
                let key = EmbeddedKey::Subscene(std::sync::Arc::as_ptr(tile));
                let Some(Embedded::Form(form)) = images.get(&key) else {
                    return Ok(());
                };
                use crate::style::properties::transform::multiply;
                use lemon_pdf::content::{ColorOperand, Matrix};
                let width = Pt::from(tile.width);
                let height = Pt::from(tile.height);
                let tile_origin = Pt::from(page_height - tile.height).0 as f32;
                let matrix = multiply(alpha.transform, [1.0, 0.0, 0.0, 1.0, 0.0, tile_origin]);
                let key = (std::sync::Arc::as_ptr(tile), matrix.map(f32::to_bits));
                let pattern = if let Some(&known) = alpha.tiles.get(&key) {
                    known
                } else {
                    let [a, b, c, d, x, y] = matrix.map(f64::from);
                    let pattern = page_context.pdf_context.write_tiling_pattern(
                        [Pt(0.0), Pt(0.0), width, height],
                        width,
                        height,
                        lemon_pdf::Matrix::new(a, b, c, d, x, y),
                        |cell| {
                            let name = cell.resources.add_xobject(*form);
                            cell.content.paint_xobject(&name)
                        },
                    )?;
                    alpha.tiles.insert(key, pattern);
                    pattern
                };
                alpha.set_opacity(page_context, f64::from(*opacity), false)?;
                let name = page_context.resources.add_tiling_pattern(pattern);
                page_context.content.save_graphics_state()?;
                page_context
                    .content
                    .set_fill_color(ColorOperand::Pattern(&name))?;
                page_context.content.rect(
                    Pt::from(bounds.x),
                    Pt::from(page_height - bounds.ymax()),
                    Pt::from(bounds.width),
                    Pt::from(bounds.height),
                )?;
                page_context.content.fill_path()?;
                page_context.content.restore_graphics_state()?;
            }
            DisplayItem::BlendGroup(group) => {
                alpha.reset(page_context)?;
                gradient::paint_blend_group(page_context, group, page_height)?
            }
            DisplayItem::ClipPath { path, even_odd } => {
                emit_path(page_context, path, page_height)?;
                let rule = if *even_odd {
                    lemon_pdf::graphics_state::FillRule::EvenOdd
                } else {
                    lemon_pdf::graphics_state::FillRule::NonZero
                };
                page_context.content.clip(rule)?;
                page_context.content.end_path()?;
            }
            &DisplayItem::FilledRect(Rect {
                x,
                y,
                width,
                height,
            }) => {
                let x = Pt::from(x);
                let y = Pt::from(page_height - y - height);
                let width = Pt::from(width);
                let height = Pt::from(height);

                page_context.content.begin_artifact(None)?;
                page_context.content.rect(x, y, width, height)?;
                page_context.content.fill_path()?;
                page_context.content.end_marked_content()?;
            }
            DisplayItem::Paragraph(par) => {
                let x = par.start_pos.0;
                let y = page_height - par.start_pos.1;

                page_context.content.begin_text()?;
                page_context
                    .content
                    .move_text_position(x.into(), y.into())?;
                let mut marked = MarkedContent::default();

                // the text that the fonts cannot describe is given where it is drawn
                let marked_ops = text::with_actual_text(&par.ops, usage);
                let ops: &[TextOperator] = marked_ops.as_deref().unwrap_or(&par.ops);
                // the encoding of the font that is selected: the text starts by selecting one
                let mut encoding = &encoding::IDENTITY;
                // text with a fully transparent colour (`visibility: hidden`, `color:
                // transparent`) is invisible text (render mode 3), which needs no transparency
                let mut invisible = false;
                for op in ops {
                    match op {
                        TextOperator::SetFont(font_name, size) => {
                            // A font that draws no glyph anywhere is not embedded (e.g.
                            // the font of text that is drawn entirely with fallback
                            // fonts). Selecting it would change nothing.
                            if let Some(font) = font_map.get(font_name) {
                                let key = page_context.resources.add_font(font.reference);
                                page_context.content.set_font(&key, (*size).into())?;
                                encoding = &font.encoding;
                            }
                        }
                        &TextOperator::SetColor(color) => {
                            let hidden = color.alpha() == 0;
                            if hidden != invisible {
                                page_context.content.set_text_rendering_mode(if hidden {
                                    3
                                } else {
                                    0
                                })?;
                                invisible = hidden;
                            }
                            if !hidden {
                                alpha.set_ink(page_context, color, false)?;
                                alpha.set_fill(page_context, color.alpha())?;
                            }
                        }
                        &TextOperator::KernedGlyphs(range) => {
                            marked.before_content(page_context, tagged)?;
                            page_context
                                .content
                                .show_text_array(&text::KernedArray::new(
                                    range,
                                    &par.ops.glyphs,
                                    encoding,
                                ))?;
                        }
                        &TextOperator::NewLine { x_offset, leading } => {
                            page_context
                                .content
                                .move_text_position(x_offset.into(), (-leading).into())?;
                        }
                        &TextOperator::SetWordSpacing(spacing) => {
                            page_context.content.set_word_spacing(Pt::from(spacing))?;
                        }
                        TextOperator::BeginActualText(text) => {
                            marked.before_content(page_context, tagged)?;
                            marked.stack.push(true);
                            page_context.content.begin_actual_text(text)?;
                        }
                        TextOperator::BeginArtifact => {
                            // page numbers, running headers and footers
                            marked.close_implicit_artifact(page_context)?;
                            marked.stack.push(true);
                            page_context.content.begin_artifact(Some(
                                lemon_pdf::content::ArtifactType::Pagination,
                            ))?;
                        }
                        TextOperator::BeginTag(tag) => match recorder.as_mut() {
                            Some(recorder) => {
                                marked.close_implicit_artifact(page_context)?;
                                marked.stack.push(true);
                                let (role, mcid) = recorder.mark(page_index, *tag);
                                page_context.content.begin_structure_content(
                                    &lemon_pdf::object::Name::from(role.to_string()),
                                    mcid as i64,
                                )?;
                            }
                            None => marked.stack.push(false),
                        },
                        TextOperator::EndMarkedContent => {
                            marked.end(page_context)?;
                        }
                        // painted by itself, at its position (see `DisplayItem::ColorGlyph`)
                        TextOperator::ColorGlyph { .. } => {}
                        &TextOperator::SetRise(rise) => {
                            page_context.content.set_text_rise(Pt::from(rise))?;
                        }
                        &TextOperator::Embed { x, y, .. } => {
                            // resolved by the display list; only the position is left
                            page_context.content.set_text_matrix(Matrix::new(
                                1.0,
                                0.0,
                                0.0,
                                1.0,
                                Pt::from(x).0,
                                Pt::from(page_height - y).0,
                            ))?;
                        }
                        &TextOperator::SetTransform(matrix) => {
                            page_context.content.set_text_matrix(Matrix::new(
                                f64::from(matrix.a),
                                f64::from(matrix.b),
                                f64::from(matrix.c),
                                f64::from(matrix.d),
                                f64::from(Pt::from(matrix.e).0),
                                f64::from(Pt::from(page_height - matrix.f).0),
                            ))?;
                        }
                    }
                }

                marked.finish(page_context)?;
                if invisible {
                    page_context.content.set_text_rendering_mode(0)?;
                }
                page_context.content.end_text()?;
            }
        }
    }

    Ok(())
}

/// Gives the image the ICC profile of its file, if it has one that a PDF can use for the image (its colour
/// space and number of components are those of the image); otherwise the image keeps its device
/// colours, which are sRGB (`DefaultRGB`), what CSS says for an image without a profile. The profile
/// is written once, however many images have it.
fn with_icc_profile(
    context: &mut DocumentContext<'_>,
    raster: &crate::image::RasterImage,
    image: lemon_pdf::image::Image,
) -> lemon_pdf::image::Image {
    let Some(profile) = raster.icc_profile() else {
        return image;
    };
    let components = image.color_space().components();
    let info = match lemon_pdf::icc::inspect_profile(&profile) {
        Ok(info) if info.components == components => info,
        Ok(info) => {
            log::warn!(
                "the ICC profile of an image has {} components and the image {}: it is ignored",
                info.components,
                components
            );
            return image;
        }
        Err(why) => {
            log::warn!("the ICC profile of an image is ignored: {why}");
            return image;
        }
    };
    if info.major_version >= 3
        && require_feature(
            context,
            lemon_pdf::conformance::Feature::IccProfileV4,
            "an image with an ICC profile of version 4",
        )
        .is_err()
    {
        // the profile is not written; the violation is noted, and write_pdf fails with it
        return image;
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    profile.hash(&mut hasher);
    let key = format!("image-profile-{:016x}-{}", hasher.finish(), profile.len());
    match context.icc_color_space(&key, || profile, i64::from(components)) {
        Ok(space) => image.with_icc_profile(space),
        Err(error) => {
            log::warn!("the ICC profile of an image cannot be written: {error}");
            image
        }
    }
}

/// Writes a JPEG or PNG image into the PDF with the colour space of its file (see [`with_icc_profile`]).
/// Both `<img>` and the `<image>` elements of SVG images embed their rasters with it, so that they
/// have the same colour handling.
pub(crate) fn write_raster(
    context: &mut DocumentContext<'_>,
    raster: &crate::image::RasterImage,
) -> Result<lemon_pdf::object::IndirectReference<lemon_pdf::image::ImageXObject>, String> {
    let pdf_image = raster.to_pdf_image()?;
    if pdf_image.has_alpha() {
        let _ = require_transparency(
            context,
            "an image with an alpha channel (it is a soft mask)",
        );
    }
    let pdf_image = with_icc_profile(context, raster, pdf_image);
    context
        .write_image(pdf_image)
        .map_err(|error| error.to_string())
}

fn paint_gouraud_mesh(
    context: &mut PageContext<'_, '_>,
    mesh: &usvg::GouraudMesh,
    height: PixelLength,
) -> Result<(), Error> {
    use lemon_pdf::mesh::{FreeFormMesh, Vertex};
    use lemon_pdf::shading::Rgb;
    // Keep an upper bound on the size of one PDF shading stream.
    const TRIANGLES_PER_SHADING: usize = 32768;
    let vertices = |triangle: &usvg::GouraudTriangle| {
        std::array::from_fn(|i| {
            let p = triangle.points[i];
            let [r, g, b, _] = triangle.colors[i].map(f64::from);
            Vertex::new(
                Pt::from(PixelLength(p.x)).0,
                Pt::from(height - PixelLength(p.y)).0,
                Rgb(r, g, b),
            )
        })
    };
    for chunk in mesh.triangles.chunks(TRIANGLES_PER_SHADING) {
        let mut stream = FreeFormMesh::new(vertices(&chunk[0]));
        for triangle in &chunk[1..] {
            stream = stream.triangle(vertices(triangle));
        }
        let shading = context
            .pdf_context
            .write_mesh_shading(&stream)
            .map_err(Error::other)?;
        let key = context.resources.add_shading(shading);
        context.content.paint_shading(&key)?;
    }
    Ok(())
}

fn paint_vector_text(
    context: &mut PageContext<'_, '_>,
    span: &display_list::VectorText,
    alpha: &mut Alpha,
    page_height: PixelLength,
    fonts: &HashMap<crate::layout::text::font::FontName, font::EmbeddedFont>,
    color_glyphs: &std::cell::RefCell<color_glyph::ColorGlyphs>,
) -> Result<(), Error> {
    if span.color_glyphs_only {
        return paint_vector_color_glyphs(context, span, page_height, color_glyphs);
    }
    let modes: &[i32] = match (span.fill.is_some(), span.stroke.is_some()) {
        (true, true) if span.stroke_first => &[1, 0],
        (true, true) => &[2],
        (true, false) => &[0],
        (false, true) => &[1],
        (false, false) => return Ok(()),
    };
    for &mode in modes {
        if let Some((color, opacity)) = span.fill.filter(|_| mode != 1) {
            alpha.set_ink(context, color, false)?;
            alpha.set_opacity(context, f64::from(opacity), false)?;
        }
        if let Some((color, opacity, style)) = span.stroke.as_ref().filter(|_| mode != 0) {
            alpha.set_ink(context, *color, true)?;
            alpha.set_opacity(context, f64::from(*opacity), true)?;
            alpha.set_path_stroke(context, style)?;
        }
        context.content.begin_text()?;
        context.content.set_text_rendering_mode(i64::from(mode))?;
        let mut current = None;
        for glyph in &span.glyphs {
            let name = &glyph.font.postscript_name;
            let Some(font) = fonts.get(name) else {
                continue;
            };
            if current != Some(name) {
                let key = context.resources.add_font(font.reference);
                context.content.set_font(&key, span.size.into())?;
                current = Some(name);
            }
            let [a, b, c, d, x, y] = glyph.transform.map(f64::from);
            context.content.set_text_matrix(Matrix::new(
                a,
                -b,
                -c,
                d,
                x * 0.75,
                (f64::from(page_height.to_px()) - y) * 0.75,
            ))?;
            context
                .content
                .show_cid_glyphs([font.encoding.code(glyph.id)])?;
        }
        context.content.end_text()?;
        if mode != 1 {
            paint_vector_color_glyphs(context, span, page_height, color_glyphs)?;
        }
    }
    Ok(())
}

fn paint_vector_color_glyphs(
    context: &mut PageContext<'_, '_>,
    span: &display_list::VectorText,
    page_height: PixelLength,
    color_glyphs: &std::cell::RefCell<color_glyph::ColorGlyphs>,
) -> Result<(), Error> {
    let Some((color, _)) = span.fill else {
        return Ok(());
    };
    for glyph in &span.glyphs {
        if !glyph.font.is_color_glyph(glyph.id) {
            continue;
        }
        let [a, b, c, d, x, y] = glyph.transform.map(f64::from);
        let scale = Pt::from(span.size).0 / f64::from(glyph.font.upem);
        color_glyphs.borrow_mut().paint(
            context,
            &glyph.font.postscript_name,
            glyph.id,
            color.clip_to_srgb(),
            [
                a * scale,
                -b * scale,
                -c * scale,
                d * scale,
                x * 0.75,
                (f64::from(page_height.to_px()) - y) * 0.75,
            ],
        )?;
    }
    Ok(())
}

/// Embeds the images and subscenes needed by the display items.
#[allow(clippy::too_many_arguments)]
fn embed_items<'a>(
    context: &mut DocumentContext<'_>,
    items: impl Iterator<Item = &'a DisplayItem>,
    page_height: PixelLength,
    images: &mut EmbeddedObjects,
    font_map: &HashMap<crate::layout::text::font::FontName, font::EmbeddedFont>,
    usage: &FontUsage,
    color_glyphs: &std::cell::RefCell<color_glyph::ColorGlyphs>,
) {
    for item in items {
        let (key, embedded) = match item {
            DisplayItem::Image { image, .. } => {
                let key = EmbeddedKey::Image(std::sync::Arc::as_ptr(image));
                if images.contains_key(&key) {
                    continue;
                }
                let embedded = match &**image {
                    crate::image::LoadedImage::Raster(raster) => {
                        write_raster(context, raster).map(Embedded::Raster)
                    }
                    crate::image::LoadedImage::Svg(_) => continue, // SVGs become DrawSubscene items during layout.
                };
                (key, embedded)
            }
            DisplayItem::BeginGroup {
                mask: Some(mask), ..
            } => {
                let key =
                    EmbeddedKey::Mask(std::sync::Arc::as_ptr(mask), page_height.to_px().to_bits());
                if images.contains_key(&key) {
                    continue;
                }
                embed_items(
                    context,
                    mask.drawing.items(),
                    page_height,
                    images,
                    font_map,
                    usage,
                    color_glyphs,
                );
                let items: Vec<_> = mask.drawing.items().collect();
                let bounds = mask.bounds;
                let bbox = [
                    Pt::from(bounds.x),
                    Pt::from(page_height - bounds.ymax()),
                    Pt::from(bounds.xmax()),
                    Pt::from(page_height - bounds.y),
                ];
                use lemon_pdf::image::ColorSpace;
                let space = if mask.luminance {
                    ColorSpace::DeviceGray
                } else {
                    ColorSpace::DeviceRGB
                };
                let group = lemon_pdf::form::TransparencyGroup::new(space);
                let embedded = context
                    .write_form(bbox, Some(group), |form| {
                        set_device_defaults(form)?;
                        paint_slice(
                            form,
                            &items,
                            page_height,
                            font_map,
                            usage,
                            images,
                            color_glyphs,
                            false,
                            &mut None,
                            0,
                            true,
                        )
                    })
                    .map(Embedded::Form)
                    .map_err(|error| error.to_string());
                (key, embedded)
            }
            DisplayItem::DrawSubscene { scene, .. }
            | DisplayItem::TilePattern { tile: scene, .. } => {
                let key = EmbeddedKey::Subscene(std::sync::Arc::as_ptr(scene));
                if images.contains_key(&key) {
                    continue;
                }
                embed_items(
                    context,
                    scene.drawing.items(),
                    scene.height,
                    images,
                    font_map,
                    usage,
                    color_glyphs,
                );
                let items: Vec<_> = scene.drawing.items().collect();
                let embedded = context
                    .write_form(
                        [Pt(0.0), Pt(0.0), scene.width.into(), scene.height.into()],
                        None,
                        |form| {
                            set_device_defaults(form)?;
                            paint_slice(
                                form,
                                &items,
                                scene.height,
                                font_map,
                                usage,
                                images,
                                color_glyphs,
                                false,
                                &mut None,
                                0,
                                true,
                            )
                        },
                    )
                    .map(Embedded::Form)
                    .map_err(|error| error.to_string());
                (key, embedded)
            }
            _ => continue,
        };
        match embedded {
            Ok(embedded) => {
                images.insert(key, embedded);
            }
            Err(error) => log::warn!("cannot embed an image or subscene: {}", error),
        }
    }
}

/// The level of PDF/A (ISO 19005) that a file is written for, like `2b` or `3u`.
///
/// Parts 2 and 3 are the ones that fit the PDF 1.7 that is written (part 4 is for PDF 2.0). Part 1
/// forbids transparency, object streams and version 4 of ICC profiles, so a file of level `1b` is
/// written without the first two, and a document that needs any of the things that it forbids is an
/// error (see [`require_transparency`]); only the level `b` of part 1 is supported. Level `b` is about the looks
/// of the pages, `u` adds that the text can be extracted, `a` that the file is tagged. Umbruch always
/// writes the maps from the glyphs to Unicode, so `u` costs nothing; `a` needs the structure tree,
/// so it does not go with `--no-tags`.
pub use lemon_pdf::conformance::PdfALevel;

/// Whether umbruch can write `level`: of PDF/A-1 only the level `b` (the level `a` needs a tagged PDF of
/// version 1.4).
pub fn check_pdfa_level_supported(level: PdfALevel) -> Result<(), String> {
    if level.part() == lemon_pdf::conformance::PdfAPart::Part1
        && level.conformance() != lemon_pdf::conformance::PdfAConformance::B
    {
        return Err(format!(
            "`{level}` is not supported: of PDF/A-1 only the level 1b is (the level 1a needs a tagged PDF of version 1.4)"
        ));
    }
    Ok(())
}

/// Parses the argument of `--pdfa`: 1b, 2a, 2b, 2u, 3a, 3b or 3u.
pub fn parse_pdfa_level(text: &str) -> Result<PdfALevel, String> {
    if matches!(text.trim().to_ascii_lowercase().as_str(), "1a" | "1u") {
        return Err(format!(
            "`{}` is not supported: of PDF/A-1 only the level 1b is (the level 1a needs a tagged PDF of version 1.4)",
            text.trim()
        ));
    }
    let level: PdfALevel = text.parse()?;
    check_pdfa_level_supported(level)?;
    Ok(level)
}

thread_local! {
    /// While a file of PDF/A-1 is written: the things that the document needs and that the file does not
    /// allow, in the order they were found.
    static PDFA1_VIOLATIONS: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// Whether the file that is written is one of PDF/A-1 (for the choices that are not about a feature, such
/// as the colour space of a colour; a feature is asked with `allows`).
pub(crate) fn pdfa1_active(context: &DocumentContext<'_>) -> bool {
    context.pdfa() == Some(lemon_pdf::conformance::PdfAPart::Part1)
}

/// Called where the writer is about to use transparency (`what` says which kind, for the message): if the
/// file does not allow it (PDF/A-1) it notes `what` and returns the error of the writer, so that the
/// writer does not write it; the error is also reported when the caller makes light of it (an image that
/// cannot be embedded is only a warning otherwise), because [`write_pdf`] fails with everything that was
/// noted. In every other file it does nothing.
pub(crate) fn require_transparency(context: &DocumentContext<'_>, what: &str) -> Result<(), Error> {
    require_feature(context, lemon_pdf::conformance::Feature::Transparency, what)
}

/// [`require_transparency`] for any feature of the writer.
pub(crate) fn require_feature(
    context: &DocumentContext<'_>,
    feature: lemon_pdf::conformance::Feature,
    what: &str,
) -> Result<(), Error> {
    match context.require(feature) {
        Ok(()) => Ok(()),
        Err(error) => {
            note_violation(what);
            Err(Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{what}: {error}"),
            ))
        }
    }
}

fn note_violation(what: &str) {
    PDFA1_VIOLATIONS.with(|violations| {
        if let Some(list) = violations.borrow_mut().as_mut() {
            if !list.iter().any(|known| known == what) {
                list.push(what.to_owned());
            }
        }
    });
}

/// The output intent of a PDF/A file is RGB, and PDF/A does not allow device CMYK colours without
/// one that is CMYK, so a CMYK image is an error. (An image has to be converted to RGB.)
fn check_pdfa_images(print_pages: &PrintPages) -> Result<(), Error> {
    fn has_cmyk<'a>(mut items: impl Iterator<Item = &'a DisplayItem>) -> bool {
        items.any(|item| match item {
            DisplayItem::Image { image, .. } => match image.as_ref() {
                crate::image::LoadedImage::Raster(raster) => raster.is_cmyk(),
                crate::image::LoadedImage::Svg(_) => false,
            },
            DisplayItem::DrawSubscene { scene, .. }
            | DisplayItem::TilePattern { tile: scene, .. } => has_cmyk(scene.drawing.items()),
            DisplayItem::BeginGroup {
                mask: Some(mask), ..
            } => has_cmyk(mask.drawing.items()),
            _ => false,
        })
    }

    let lists = print_pages
        .pages
        .iter()
        .chain(&print_pages.islands)
        .map(|page| &page.display_list);
    if lists.into_iter().any(|list| has_cmyk(list.items())) {
        return Err(Error::new(
            std::io::ErrorKind::InvalidInput,
            "the document has a CMYK image, which PDF/A does not allow (the colours are sRGB): convert it to RGB",
        ));
    }
    Ok(())
}

/// The configuration of the document: the profile of the level, with the features that it supports
/// switched on. The level is known when the program runs, so every case makes its own profile: the
/// levels of PDF/A-1 have no object streams (ISO 19005-1, 6.1.4), and the compiler does not let them
/// enable them. A level that is added to lemon_pdf is a compile error here until it is dealt with.
fn output_config(pdfa: Option<PdfALevel>, compress: bool) -> lemon_pdf::conformance::WriterConfig {
    use lemon_pdf::conformance::standard::*;
    use lemon_pdf::conformance::{
        AllowsObjectStreams, NoStandard, OutputProfile, PdfVersion, Standard, V17, WriterConfig,
    };

    /// The levels that have no object streams.
    fn plain<V: PdfVersion, S: Standard>(compress: bool) -> WriterConfig {
        let profile = OutputProfile::<V, S>::new();
        if compress {
            profile.enable_compression()
        } else {
            profile
        }
        .config()
    }
    /// The levels that have them: smaller files.
    fn compact<S: AllowsObjectStreams>(compress: bool) -> WriterConfig {
        let profile = OutputProfile::<V17, S>::new().enable_object_streams();
        if compress {
            profile.enable_compression()
        } else {
            profile
        }
        .config()
    }
    match pdfa {
        None => compact::<NoStandard>(compress),
        Some(PdfALevel::Pdfa1a) => plain::<V17, Pdfa1a>(compress),
        Some(PdfALevel::Pdfa1b) => plain::<V17, Pdfa1b>(compress),
        Some(PdfALevel::Pdfa2a) => compact::<Pdfa2a>(compress),
        Some(PdfALevel::Pdfa2b) => compact::<Pdfa2b>(compress),
        Some(PdfALevel::Pdfa2u) => compact::<Pdfa2u>(compress),
        Some(PdfALevel::Pdfa3a) => compact::<Pdfa3a>(compress),
        Some(PdfALevel::Pdfa3b) => compact::<Pdfa3b>(compress),
        Some(PdfALevel::Pdfa3u) => compact::<Pdfa3u>(compress),
    }
}

/// Writes the pages as a PDF to `output`. If `tagged`, it is a tagged PDF whose structure tree is the
/// `structure` of the pages. With a `pdfa` level the file is written to conform to it.
///
/// With PDF/A-1 the whole file is held back until it is known to conform, so that nothing is written
/// for a document that does not.
pub fn write_pdf<W: Write>(
    mut output: W,
    print_pages: &PrintPages,
    no_filter: bool,
    crop: bool,
    tagged: bool,
    pdfa: Option<PdfALevel>,
) -> Result<(), Error> {
    if !pdfa.is_some_and(|level| level.part() == lemon_pdf::conformance::PdfAPart::Part1) {
        return write_pdf_to(output, print_pages, no_filter, crop, tagged, pdfa);
    }
    // PDF/A-1 forbids transparency, which the writer meets at many places: every one of them notes
    // what it met, and the file is not kept if there was any
    PDFA1_VIOLATIONS.with(|violations| *violations.borrow_mut() = Some(Vec::new()));
    let mut buffer = Vec::new();
    let result = write_pdf_to(&mut buffer, print_pages, no_filter, crop, tagged, pdfa);
    let violations = PDFA1_VIOLATIONS
        .with(|violations| violations.borrow_mut().take())
        .unwrap_or_default();
    if !violations.is_empty() {
        return Err(Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "the document cannot be written as PDF/A-1, which does not allow: {}",
                violations.join("; ")
            ),
        ));
    }
    result?;
    output.write_all(&buffer)?;
    output.flush()
}

fn write_pdf_to<W: Write>(
    output: W,
    print_pages: &PrintPages,
    no_filter: bool,
    crop: bool,
    tagged: bool,
    pdfa: Option<PdfALevel>,
) -> Result<(), Error> {
    if pdfa.is_some() {
        // before the file is made, so that there is none if there is an error
        check_pdfa_images(print_pages)?;
    }
    let mut context = DocumentContext::new(BufWriter::new(output), output_config(pdfa, !no_filter));

    let structure = &print_pages.structure;
    let outline = &print_pages.outline;
    let named_destinations = &print_pages.named_destinations;
    let page_labels = &print_pages.page_labels;
    // Page geometry for destinations, including links from other pages.
    let page_sizes: Vec<(
        crate::display_list::Rect,
        crate::style::properties::computed::PixelLength,
    )> = print_pages
        .pages
        .iter()
        .map(|page| (page.content_rect.clone(), page.height))
        .collect();
    let mut recorder = tagged.then(|| TagRecorder::new(&structure, print_pages.pages.len()));
    if structure.title.is_some() {
        context.set_display_doc_title(true);
    }
    // the document information dictionary and the XMP packet say the same
    let metadata = &structure.metadata;
    let date = metadata
        .date
        .or_else(crate::metadata::Timestamp::from_environment);
    let producer = format!("Umbruch {}", env!("CARGO_PKG_VERSION"));
    {
        let info = &mut context.document_info;
        let mut set = |key: &str, value: String| {
            info.insert(key.to_owned(), TextString(value));
        };
        if let Some(title) = &structure.title {
            set("Title", title.clone());
        }
        if !metadata.authors.is_empty() {
            set("Author", metadata.authors.join(", "));
        }
        if let Some(description) = &metadata.description {
            set("Subject", description.clone());
        }
        if let Some(keywords) = &metadata.keywords {
            set("Keywords", keywords.clone());
        }
        if let Some(creator) = &metadata.creator {
            set("Creator", creator.clone());
        }
        set("Producer", producer);
        if let Some(date) = date {
            set("CreationDate", date.pdf());
            set("ModDate", date.pdf());
        }
    }
    if let Some(lang) = &structure.lang {
        context.set_lang(lang);
    }
    if tagged {
        // PDF/UA (ISO 14289-1 7.2, 7.1) needs both
        if structure.lang.is_none() {
            log::warn!("The document has no `lang`: the PDF does not conform to PDF/UA.");
        }
        if structure.title.is_none() {
            log::warn!("The document has no `<title>`: the PDF does not conform to PDF/UA.");
        }
    }
    context.set_xmp(&xmp_metadata(&structure, date, tagged))?;
    if pdfa.is_some() {
        // device colours (everything that is painted) are sRGB, which the output intent says
        use lemon_pdf::output_intent::{OutputIntentDesc, OutputIntentSubtype};
        context.add_output_intent(OutputIntentDesc {
            subtype: OutputIntentSubtype::PdfA,
            output_condition_identifier: "sRGB IEC61966-2.1".to_owned(),
            info: Some("sRGB IEC61966-2.1".to_owned()),
            profile: lemon_pdf::icc::srgb_profile(),
            components: 3,
        })?;
    }
    // All pages get their references up front so that links can point to later pages.
    let page_references: Vec<IndirectReference<Page>> = (0..print_pages.pages.len())
        .map(|_| context.create_reference())
        .collect();

    // The fonts are embedded with the glyphs that the document draws. The glyphs of the text of
    // SVG images are shown with the embedded fonts of the document too, so the fonts of those
    // are added to the font map first.
    // (in a map of the document's own, which holds only handles: the pages are not changed)
    let mut fonts = print_pages.font_map.clone();
    let usage = crate::font_usage::collect(&print_pages.pages, &mut fonts);

    // The colour glyphs of the page and of the SVG images, painted by one code path. The fonts are
    // known once the fonts of the SVG text have been added to the font map.
    let color_glyphs = std::cell::RefCell::new(color_glyph::ColorGlyphs::new(&fonts));

    let mut font_map = HashMap::new();
    for (font_name, glyphs) in usage.fonts() {
        let Some(font) = fonts.get(font_name) else {
            continue;
        };
        log::info!("Embedding font {} into PDF file.", font_name);
        let font = font::embed_into_pdf(font, glyphs, &mut context)?;
        font_map.insert(font_name.into(), font);
    }

    // Every image is embedded once, however often it is painted.
    let mut images = EmbeddedObjects::new();
    for page in &print_pages.pages {
        embed_items(
            &mut context,
            page.display_list.items(),
            page.height,
            &mut images,
            &font_map,
            &usage,
            &color_glyphs,
        );
    }

    log::info!("Write {} pages.", print_pages.pages.len());

    for (page_index, print_page) in print_pages.pages.iter().enumerate() {
        let mut page = Page::new();
        let page_height = print_page.height;
        if tagged {
            // the key of the page in the parent tree; annotations follow the order of the
            // structure tree
            page.struct_parents = Some(page_index as i64);
            page.tabs = Some(Name::from("S"));
        }

        if crop {
            page.set_media_box(MediaBox::new(
                print_page.content_rect.x.into(),
                (page_height - print_page.content_rect.y).into(),
                print_page.content_rect.xmax().into(),
                (page_height - print_page.content_rect.ymax()).into(),
            ));
        } else {
            page.set_media_box(MediaBox::new(
                Pt(0.0),
                Pt(0.0),
                print_page.width.into(),
                print_page.height.into(),
            ));
        }

        page.add_content(&mut context, |page_context| {
            // device colours (and images and shadings, which have only those) are sRGB, in every
            // viewer, instead of whatever the viewer takes the device to be
            set_device_defaults(page_context)?;
            paint_items(
                page_context,
                &print_page.display_list,
                page_height,
                &font_map,
                &usage,
                &images,
                &color_glyphs,
                tagged,
                &mut recorder,
                page_index,
            )?;

            Ok(())
        })?;

        // Write the annotations of this page (currently only hyperlinks). The media box of a
        // cropped page starts at the content rect, so link coordinates must be offset by it.
        for hyperlink in print_pages
            .hyperlinks
            .iter()
            .filter(|link| link.page == page_index)
        {
            let (offset_x, offset_y) = if crop {
                (print_page.content_rect.x, print_page.content_rect.y)
            } else {
                (
                    crate::style::properties::computed::PixelLength(0.0),
                    crate::style::properties::computed::PixelLength(0.0),
                )
            };
            let xmin = hyperlink.rect.x - offset_x;
            let ymin = hyperlink.rect.y - offset_y;
            let xmax = hyperlink.rect.xmax() - offset_x;
            let ymax = hyperlink.rect.ymax() - offset_y;

            use lemon_pdf::annotation::{GoToAction, LinkAction, UriAction};
            let action = if let Some(destination) =
                hyperlink.destination.as_ref().and_then(|destination| {
                    pdf_destination(destination, &page_references, &page_sizes, crop)
                }) {
                LinkAction::GoTo(GoToAction { destination })
            } else {
                LinkAction::Uri(UriAction {
                    uri: ByteString::from(hyperlink.href.as_str()),
                })
            };

            // the annotation is the content of the `Link` element of the structure tree, next to
            // the text of the link
            let link_node = hyperlink.node;
            let struct_parent = match (recorder.as_mut(), link_node) {
                (Some(recorder), Some(_)) => Some(recorder.annotation_key()),
                _ => None,
            };
            let contents = link_node
                .and_then(|node| structure.nodes[node as usize].link_text.clone())
                .or_else(|| Some(hyperlink.href.clone()))
                .map(TextString);

            let mut link = lemon_pdf::annotation::LinkAnnotation::new(
                [
                    Pt::from(xmin),
                    Pt::from(page_height - ymin - (ymax - ymin)),
                    Pt::from(xmax),
                    Pt::from(page_height - ymin),
                ],
                action,
            );
            link.contents = contents;
            link.struct_parent = struct_parent;
            let annotation = lemon_pdf::annotation::Annotation::Link(link);
            let annotation = page.add_annotation(&mut context, annotation)?;
            if let (Some(recorder), Some(node), Some(key)) =
                (recorder.as_mut(), link_node, struct_parent)
            {
                recorder.add_annotation(node, page_index, annotation, key);
            }
        }

        context.add_reserved_page(page_references[page_index], page)?;
    }
    {
        use crate::layout::margin_boxes::LabelStyle;
        use lemon_pdf::page_labels::{PageLabel, PageLabelStyle};
        context.set_page_labels(page_labels.iter().map(|range| {
            let style = range.style.map(|style| match style {
                LabelStyle::Decimal => PageLabelStyle::Decimal,
                LabelStyle::LowerRoman => PageLabelStyle::LowerRoman,
                LabelStyle::UpperRoman => PageLabelStyle::UpperRoman,
                LabelStyle::LowerLetters => PageLabelStyle::LowerLetters,
                LabelStyle::UpperLetters => PageLabelStyle::UpperLetters,
            });
            let mut label = PageLabel {
                style,
                prefix: None,
                start: style.map(|_| range.start),
            };
            if !range.prefix.is_empty() {
                label = label.with_prefix(range.prefix.clone());
            }
            (range.first_page, label)
        }));
    }
    context.set_named_destinations(named_destinations.iter().filter_map(|(id, destination)| {
        Some((
            if id.is_ascii() {
                id.as_bytes().to_vec()
            } else {
                // PDF readers recognize Unicode destination names by the UTF-16BE BOM.
                std::iter::once(0xfeff)
                    .chain(id.encode_utf16())
                    .flat_map(u16::to_be_bytes)
                    .collect()
            },
            pdf_destination(destination, &page_references, &page_sizes, crop)?,
        ))
    }));
    write_outline(&mut context, &outline, &page_references, &page_sizes, crop)?;
    if !outline.is_empty() {
        // viewers open the panel of the bookmarks
        context.set_page_mode(lemon_pdf::PageMode::UseOutlines);
    }
    if let Some(recorder) = recorder {
        recorder.finish(&mut context, &page_references)?;
    }
    context.finish()?;

    Ok(())
}

/// The destination in the PDF of a position of the layout: the page and the point on it (which
/// is measured from the bottom left corner of the page, and from the content of a cropped page).
fn pdf_destination(
    destination: &crate::layout::components::GoToDestination,
    page_references: &[IndirectReference<Page>],
    page_sizes: &[(
        crate::display_list::Rect,
        crate::style::properties::computed::PixelLength,
    )],
    crop: bool,
) -> Option<lemon_pdf::annotation::Destination> {
    let (&page, (content_rect, page_height)) = (
        page_references.get(destination.page)?,
        page_sizes.get(destination.page)?,
    );
    let (offset_x, offset_y) = if crop {
        (content_rect.x, content_rect.y)
    } else {
        Default::default()
    };
    Some(lemon_pdf::annotation::Destination {
        page,
        point: (
            Pt::from(destination.x - offset_x),
            Pt::from(*page_height - (destination.y - offset_y)),
        ),
    })
}

/// Writes the outline (bookmarks) of the PDF from the headings of the document: a heading of
/// level n becomes a child of the closest preceding heading of a lower level. Levels may be
/// skipped (an `h3` right after an `h1` is a child of the `h1`).
fn write_outline(
    context: &mut DocumentContext<'_>,
    entries: &[crate::layout::components::OutlineEntry],
    page_references: &[IndirectReference<Page>],
    page_sizes: &[(
        crate::display_list::Rect,
        crate::style::properties::computed::PixelLength,
    )],
    crop: bool,
) -> Result<(), Error> {
    use lemon_pdf::outline::OutlineItem;

    let mut roots: Vec<OutlineItem> = Vec::new();
    let mut open: Vec<(u8, OutlineItem)> = Vec::new();
    fn close_to(roots: &mut Vec<OutlineItem>, open: &mut Vec<(u8, OutlineItem)>, level: u8) {
        while open
            .last()
            .is_some_and(|(open_level, _)| *open_level >= level)
        {
            let (_, item) = open.pop().unwrap();
            match open.last_mut() {
                Some((_, parent)) => parent.children.push(item),
                None => roots.push(item),
            }
        }
    }
    for entry in entries {
        let Some(destination) =
            pdf_destination(&entry.destination, page_references, page_sizes, crop)
        else {
            continue;
        };
        let mut item = OutlineItem::new(entry.title.clone(), destination);
        item.open = !entry.closed;
        close_to(&mut roots, &mut open, entry.level);
        open.push((entry.level, item));
    }
    close_to(&mut roots, &mut open, 0);
    context.set_outlines(&roots)?;
    Ok(())
}

/// The XMP metadata of the document (ISO 32000-1 14.3.2). A tagged document claims conformance to PDF/UA-1
/// (`pdfuaid:part`, ISO 14289-1 5); PDF/UA also wants the title in `dc:title` (7.1). The identification of
/// PDF/A is the level of the document.
fn xmp_metadata(
    structure: &crate::tagging::StructureTree,
    date: Option<crate::metadata::Timestamp>,
    tagged: bool,
) -> lemon_pdf::xmp::XmpMetadata {
    let metadata = &structure.metadata;
    lemon_pdf::xmp::XmpMetadata {
        title: structure.title.clone(),
        language: structure.lang.clone(),
        authors: metadata.authors.clone(),
        description: metadata.description.clone(),
        keywords: metadata.keywords.clone(),
        creator_tool: metadata.creator.clone(),
        producer: Some(format!("Umbruch {}", env!("CARGO_PKG_VERSION"))),
        create_date: date.map(|date| date.xmp()),
        modify_date: date.map(|date| date.xmp()),
        pdfua_part: tagged.then_some(1),
    }
}

/// Constructs the path (without painting it) on the page.
pub(crate) fn emit_path(
    page_context: &mut lemon_pdf::content::PageContext<'_, '_>,
    path: &[display_list::PathSegment],
    page_height: PixelLength,
) -> Result<(), Error> {
    emit_path_with(page_context, path.iter().copied(), |p| {
        (Pt::from(p.x), Pt::from(page_height - p.y))
    })
}

pub(crate) fn emit_path_with(
    page_context: &mut PageContext<'_, '_>,
    path: impl IntoIterator<Item = display_list::PathSegment>,
    pt: impl Fn(display_list::Point) -> (Pt, Pt),
) -> Result<(), Error> {
    use display_list::PathSegment;
    for segment in path {
        match segment {
            PathSegment::MoveTo(p) => {
                let (x, y) = pt(p);
                page_context.content.move_to(x, y)?
            }
            PathSegment::LineTo(p) => {
                let (x, y) = pt(p);
                page_context.content.line_to(x, y)?
            }
            PathSegment::CurveTo(c1, c2, end) => {
                let (x1, y1) = pt(c1);
                let (x2, y2) = pt(c2);
                let (x3, y3) = pt(end);
                page_context.content.curve_to(x1, y1, x2, y2, x3, y3)?
            }
            PathSegment::Close => page_context.content.close_path()?,
        }
    }
    Ok(())
}
