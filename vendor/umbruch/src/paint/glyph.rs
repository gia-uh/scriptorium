//! Paint color glyphs with scene layers and image brushes.

use anyrender::{AntiAliasing, PaintScene};
use kurbo::{Affine, BezPath, Rect};
use peniko::{
    BlendMode, Color, ColorStop, Compose, Fill, Gradient, ImageAlphaType, ImageBrush, ImageData,
    ImageFormat, Mix,
};
use read_fonts::model::glyph::bitmap::{BitmapGlyph, Origin, Pixels};
use read_fonts::model::glyph::color::{CompositeMode, Extend};
use read_fonts::types::GlyphId;

use crate::color_glyph::{self, Node, Segment};
use crate::engine::Result;
use crate::layout::text::font::Font;

pub(super) fn colr(
    scene: &mut impl PaintScene,
    font: &Font,
    id: GlyphId,
    size: f32,
    color: Color,
    transform: Affine,
) -> bool {
    let Some(nodes) = color_glyph::read(&font.face, id, color.components) else {
        return false;
    };
    let scale = f64::from(size) / f64::from(font.upem);
    let transform = transform * Affine::scale_non_uniform(scale, -scale);
    let extent = 8.0 * f64::from(font.upem);
    let bounds = Rect::new(-extent, -extent, extent, extent);
    scene.push_layer(
        Fill::NonZero,
        Mix::Normal,
        1.0,
        transform,
        &bounds,
        None,
        None,
    );
    paint_nodes(scene, &nodes, transform, bounds);
    scene.pop_layer();
    true
}

fn paint_nodes(scene: &mut impl PaintScene, nodes: &[Node], transform: Affine, bounds: Rect) {
    use crate::color_glyph::Fill as ColorFill;

    for node in nodes {
        match node {
            Node::Fill(ColorFill::Solid(rgba)) => {
                scene.fill(
                    Fill::NonZero,
                    transform,
                    Color::new(*rgba),
                    None,
                    &bounds,
                    AntiAliasing::Enabled,
                );
            }
            Node::Fill(fill) => {
                let (gradient, stops, extend, brush_transform) = match fill {
                    ColorFill::Linear {
                        from,
                        to,
                        stops,
                        extend,
                    } => (
                        Gradient::new_linear(to_point(*from), to_point(*to)),
                        stops,
                        extend,
                        None,
                    ),
                    ColorFill::Radial {
                        start: (x0, y0, r0),
                        end: (x1, y1, r1),
                        stops,
                        extend,
                    } => (
                        Gradient::new_two_point_radial(
                            to_point((*x0, *y0)),
                            *r0,
                            to_point((*x1, *y1)),
                            *r1,
                        ),
                        stops,
                        extend,
                        None,
                    ),
                    ColorFill::Sweep {
                        center: (x, y),
                        start,
                        end,
                        stops,
                        extend,
                    } => (
                        // The stored angles are counterclockwise in the glyph's y-up space.
                        // Flip the brush's y axis to use Peniko's clockwise sweep.
                        Gradient::new_sweep(
                            to_point((*x, -*y)),
                            -start.to_radians(),
                            -end.to_radians(),
                        ),
                        stops,
                        extend,
                        Some(Affine::scale_non_uniform(1.0, -1.0)),
                    ),
                    ColorFill::Solid(_) => unreachable!(),
                };
                match stops.as_slice() {
                    [] => {}
                    [(_, rgba)] => scene.fill(
                        Fill::NonZero,
                        transform,
                        Color::new(*rgba),
                        None,
                        &bounds,
                        AntiAliasing::Enabled,
                    ),
                    _ => {
                        let extend = match extend {
                            Extend::Repeat => peniko::Extend::Repeat,
                            Extend::Reflect => peniko::Extend::Reflect,
                            _ => peniko::Extend::Pad,
                        };
                        let mut gradient = gradient.with_extend(extend);
                        gradient.stops.extend(
                            stops
                                .iter()
                                .map(|&(offset, rgba)| ColorStop::from((offset, Color::new(rgba)))),
                        );
                        scene.fill(
                            Fill::NonZero,
                            transform,
                            &gradient,
                            brush_transform,
                            &bounds,
                            AntiAliasing::Enabled,
                        );
                    }
                }
            }
            Node::Clip(segments, children) => {
                let mut path = BezPath::new();
                for segment in segments {
                    match *segment {
                        Segment::Move(x, y) => path.move_to(to_point((x, y))),
                        Segment::Line(x, y) => path.line_to(to_point((x, y))),
                        Segment::Quad(x1, y1, x, y) => {
                            path.quad_to(to_point((x1, y1)), to_point((x, y)))
                        }
                        Segment::Curve(x1, y1, x2, y2, x, y) => {
                            path.curve_to(to_point((x1, y1)), to_point((x2, y2)), to_point((x, y)))
                        }
                        Segment::Close => path.close_path(),
                    }
                }
                scene.push_clip_layer(Fill::NonZero, transform, &path);
                paint_nodes(scene, children, transform, bounds);
                scene.pop_layer();
            }
            Node::ClipBox([x0, y0, x1, y1], children) => {
                let clip = Rect::new(
                    f64::from(*x0),
                    f64::from(*y0),
                    f64::from(*x1),
                    f64::from(*y1),
                );
                scene.push_clip_layer(Fill::NonZero, transform, &clip);
                paint_nodes(scene, children, transform, bounds);
                scene.pop_layer();
            }
            Node::Transform(matrix, children) => {
                paint_nodes(
                    scene,
                    children,
                    transform * Affine::new(matrix.map(f64::from)),
                    bounds,
                );
            }
            Node::Layer(mode, children) => {
                scene.push_layer(
                    Fill::NonZero,
                    blend(*mode),
                    1.0,
                    transform,
                    &bounds,
                    None,
                    None,
                );
                paint_nodes(scene, children, transform, bounds);
                scene.pop_layer();
            }
        }
    }
}

fn to_point((x, y): (f32, f32)) -> (f64, f64) {
    (f64::from(x), f64::from(y))
}

fn blend(mode: CompositeMode) -> BlendMode {
    match mode {
        CompositeMode::Clear => Compose::Clear.into(),
        CompositeMode::Src => Compose::Copy.into(),
        CompositeMode::Dest => Compose::Dest.into(),
        CompositeMode::SrcOver => Compose::SrcOver.into(),
        CompositeMode::DestOver => Compose::DestOver.into(),
        CompositeMode::SrcIn => Compose::SrcIn.into(),
        CompositeMode::DestIn => Compose::DestIn.into(),
        CompositeMode::SrcOut => Compose::SrcOut.into(),
        CompositeMode::DestOut => Compose::DestOut.into(),
        CompositeMode::SrcAtop => Compose::SrcAtop.into(),
        CompositeMode::DestAtop => Compose::DestAtop.into(),
        CompositeMode::Xor => Compose::Xor.into(),
        CompositeMode::Plus => Compose::Plus.into(),
        CompositeMode::Screen => Mix::Screen.into(),
        CompositeMode::Overlay => Mix::Overlay.into(),
        CompositeMode::Darken => Mix::Darken.into(),
        CompositeMode::Lighten => Mix::Lighten.into(),
        CompositeMode::ColorDodge => Mix::ColorDodge.into(),
        CompositeMode::ColorBurn => Mix::ColorBurn.into(),
        CompositeMode::HardLight => Mix::HardLight.into(),
        CompositeMode::SoftLight => Mix::SoftLight.into(),
        CompositeMode::Difference => Mix::Difference.into(),
        CompositeMode::Exclusion => Mix::Exclusion.into(),
        CompositeMode::Multiply => Mix::Multiply.into(),
        CompositeMode::HslHue => Mix::Hue.into(),
        CompositeMode::HslSaturation => Mix::Saturation.into(),
        CompositeMode::HslColor => Mix::Color.into(),
        CompositeMode::HslLuminosity => Mix::Luminosity.into(),
        _ => BlendMode::default(),
    }
}

pub(super) fn bitmap(
    scene: &mut impl PaintScene,
    font: &Font,
    bitmap: BitmapGlyph<'_>,
    size: f32,
    transform: Affine,
) -> Result<bool> {
    let brush = match bitmap.pixels() {
        Pixels::Png(bytes) => super::decode_bitmap(bytes, image::ImageFormat::Png)?,
        Pixels::Bgra(bgra) => ImageBrush::new(ImageData {
            data: peniko::Blob::new(std::sync::Arc::new(bgra.data().to_vec())),
            format: ImageFormat::Bgra8,
            alpha_type: ImageAlphaType::AlphaPremultiplied,
            width: bgra.width(),
            height: bgra.height(),
        }),
        Pixels::Mask(_) => return Ok(false),
    };
    let size = f64::from(size);
    let unit = size / f64::from(font.upem);
    let sx = size / f64::from(bitmap.ppem_x());
    let sy = size / f64::from(bitmap.ppem_y());
    let x = f64::from(bitmap.x_bearing()) * unit + f64::from(bitmap.inner_x_bearing()) * sx;
    let mut y = -f64::from(bitmap.y_bearing()) * unit - f64::from(bitmap.inner_y_bearing()) * sy;
    if bitmap.origin() == Origin::BottomLeft {
        y -= f64::from(brush.image.height) * sy;
    }
    let transform = transform * Affine::translate((x, y)) * Affine::scale_non_uniform(sx, sy);
    let bounds = Rect::new(
        0.0,
        0.0,
        f64::from(brush.image.width),
        f64::from(brush.image.height),
    );
    scene.fill(
        Fill::NonZero,
        transform,
        brush.as_ref(),
        None,
        &bounds,
        AntiAliasing::Enabled,
    );
    Ok(true)
}
