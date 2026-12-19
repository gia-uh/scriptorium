//! Converts between SVG paint colors and the document’s CSS colors.

#[derive(Debug)]
pub struct SvgColorParser;

impl usvg::ColorParser for SvgColorParser {
    fn parse(&self, text: &str) -> Option<(usvg::Color, u8)> {
        use crate::style::properties::computed::{IccSpace, PaintColor};
        use usvg::{WideColor, WideSpace};
        let color = crate::style::properties::specified::parse_color_text(text)?;
        if matches!(color, cssparser_color::Color::CurrentColor) {
            return None;
        }
        let paint = crate::style::properties::color::color_to_paint(color);
        let srgb = paint.clip_to_srgb();
        let mut out = usvg::Color::new_rgb(srgb.red, srgb.green, srgb.blue);
        out.wide = match paint {
            PaintColor::Srgb(_) => None,
            PaintColor::Icc(icc) => Some(WideColor {
                space: match icc.space {
                    IccSpace::SrgbLinear => WideSpace::SrgbLinear,
                    IccSpace::DisplayP3 => WideSpace::DisplayP3,
                    IccSpace::DisplayP3Linear => WideSpace::DisplayP3Linear,
                    IccSpace::A98Rgb => WideSpace::A98Rgb,
                    IccSpace::ProphotoRgb => WideSpace::ProphotoRgb,
                    IccSpace::Rec2020 => WideSpace::Rec2020,
                },
                components: icc.components(),
            }),
            PaintColor::Xyz(xyz) => Some(WideColor {
                space: WideSpace::Xyz,
                components: xyz.components(),
            }),
        };
        Some((out, paint.alpha()))
    }
}

/// The colour that the subscene paints for `color`: the wide one where there is one, else sRGB.
pub(crate) fn paint_color(color: usvg::Color) -> crate::style::properties::computed::PaintColor {
    use crate::style::properties::computed::{IccColor, IccSpace, PaintColor, XyzColor};
    use usvg::WideSpace;
    let Some(wide) = color.wide else {
        return PaintColor::srgb(color.red, color.green, color.blue, 255);
    };
    let [a, b, c] = wide.components;
    let space = match wide.space {
        WideSpace::Xyz => return PaintColor::Xyz(XyzColor::new(a, b, c, 255)),
        WideSpace::SrgbLinear => IccSpace::SrgbLinear,
        WideSpace::DisplayP3 => IccSpace::DisplayP3,
        WideSpace::DisplayP3Linear => IccSpace::DisplayP3Linear,
        WideSpace::A98Rgb => IccSpace::A98Rgb,
        WideSpace::ProphotoRgb => IccSpace::ProphotoRgb,
        WideSpace::Rec2020 => IccSpace::Rec2020,
    };
    PaintColor::Icc(IccColor::new(space, a, b, c, 255))
}
