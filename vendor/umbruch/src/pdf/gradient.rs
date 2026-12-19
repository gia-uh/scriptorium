//! Paints gradients with PDF shadings.
//!
//! Linear gradients are axial shadings and radial gradients radial shadings, drawn with a
//! transformation that turns the unit circle into the ellipse of the gradient. Conic gradients
//! have no counterpart in PDF and are a mesh of Coons patches, one for every sector of a few
//! degrees. A gradient whose colour stops have different opacities is painted through a soft
//! mask that has the opacities as a shading of gray levels.

use std::io::{Error, ErrorKind};

use lemon_pdf::Pt;
use lemon_pdf::content::{ColorOperand, Matrix, PageContext};
use lemon_pdf::form::TransparencyGroup;
use lemon_pdf::graphics_state::{ExtGState, FillRule, SoftMask};
use lemon_pdf::image::ColorSpace;
use lemon_pdf::mesh::{CoonsMesh, Patch};
use lemon_pdf::object::PdfFormat;
use lemon_pdf::shading::{
    AxialShading, Circle, Color, ColorStop, Gradient, Gray, Point, RadialShading, Rgb, Shading,
};

use crate::display_list::BlendGroup;
use crate::style::properties::computed::PaintColor;
use crate::style::properties::computed::PixelLength;
use crate::style::properties::gradient::{Geometry, Resolved, ResolvedStop};
use crate::style::properties::specified::BlendMode;

/// The width of the sectors of a conic gradient, in turns. Each sector is straight and has
/// colours that are linear in the angle, so this is the accuracy of the gradient.
const CONIC_SECTORS: usize = 180;

fn invalid(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::new(ErrorKind::InvalidData, error)
}

/// A shading with the transformation that has to be applied before painting it.
struct Built {
    shading: Shading,
    /// `[a b c d e f]` for the `cm` operator.
    matrix: Option<[f64; 6]>,
}

/// Maps layout coordinates (in pixels, y pointing down) to PDF user space.
#[derive(Copy, Clone)]
struct Space {
    page_height: PixelLength,
}

impl Space {
    fn x(self, x: f32) -> f64 {
        Pt::from(PixelLength(x)).0
    }

    fn y(self, y: f32) -> f64 {
        Pt::from(self.page_height - PixelLength(y)).0
    }

    fn length(self, length: f32) -> f64 {
        Pt::from(PixelLength(length)).0
    }
}

/// The shading of `gradient` with the colours that `to_color` makes of the stops.
fn build<C: Color>(
    context: &mut PageContext<'_, '_>,
    space: Space,
    gradient: &Resolved,
    to_color: impl Fn([f32; 4]) -> C,
) -> Result<Built, Error> {
    if let Geometry::Conic { .. } = gradient.geometry {
        return Ok(Built {
            shading: conic(context, space, gradient, to_color)?,
            matrix: None,
        });
    }
    let stops: Vec<ColorStop<C>> = gradient
        .stops
        .iter()
        .map(|stop| ColorStop::new(f64::from(stop.offset), to_color(stop.color)))
        .collect();
    let function = Gradient::new(&stops).map_err(invalid)?.extended();
    match gradient.geometry {
        Geometry::Linear { start, end } => {
            let shading = AxialShading::new(
                Point::new(space.x(start.0), space.y(start.1)),
                Point::new(space.x(end.0), space.y(end.1)),
                &function,
            );
            Ok(Built {
                shading: shading.into(),
                matrix: None,
            })
        }
        Geometry::Radial { center, radius } => {
            // the unit circle, scaled to the ellipse
            let circle = |radius| Circle {
                x: Pt(0.0),
                y: Pt(0.0),
                radius: Pt(radius),
            };
            let shading = RadialShading::new(circle(0.0), circle(1.0), &function);
            Ok(Built {
                shading: shading.into(),
                matrix: Some([
                    space.length(radius.0),
                    0.0,
                    0.0,
                    space.length(radius.1),
                    space.x(center.0),
                    space.y(center.1),
                ]),
            })
        }
        Geometry::FocalRadial {
            start,
            start_radius,
            end,
            end_radius,
        } => {
            let circle = |(x, y), radius| Circle {
                x: Pt(space.x(x)),
                y: Pt(space.y(y)),
                radius: Pt(space.length(radius)),
            };
            let shading = RadialShading::new(
                circle(start, start_radius),
                circle(end, end_radius),
                &function,
            );
            Ok(Built {
                shading: shading.into(),
                matrix: None,
            })
        }
        Geometry::Conic { .. } => unreachable!(),
    }
}

/// The colours at the start and the end of the part of the gradient between offsets `a` and
/// `b`, which has no stop in its inside.
fn colors_between(stops: &[ResolvedStop], a: f32, b: f32) -> ([f32; 4], [f32; 4]) {
    let middle = (a + b) / 2.0;
    let first = stops[0];
    let last = stops[stops.len() - 1];
    if middle <= first.offset {
        return (first.color, first.color);
    }
    if middle >= last.offset {
        return (last.color, last.color);
    }
    let index = stops
        .windows(2)
        .position(|pair| pair[0].offset <= middle && middle < pair[1].offset)
        .unwrap_or(0);
    let (from, to) = (stops[index], stops[index + 1]);
    let at = |offset: f32| {
        let t = ((offset - from.offset) / (to.offset - from.offset)).clamp(0.0, 1.0);
        let mut color = [0.0; 4];
        for i in 0..4 {
            color[i] = from.color[i] + (to.color[i] - from.color[i]) * t;
        }
        color
    };
    (at(a), at(b))
}

/// The mesh of a conic gradient.
fn conic<C: Color>(
    context: &mut PageContext<'_, '_>,
    space: Space,
    gradient: &Resolved,
    to_color: impl Fn([f32; 4]) -> C,
) -> Result<Shading, Error> {
    let Geometry::Conic {
        center,
        from,
        radius,
    } = gradient.geometry
    else {
        unreachable!("only conic gradients are meshes")
    };

    // The boundaries of the sectors: regularly spaced and at every stop, so that the colour is
    // linear inside of a sector.
    let mut offsets: Vec<f32> = (0..=CONIC_SECTORS)
        .map(|i| i as f32 / CONIC_SECTORS as f32)
        .collect();
    offsets.extend(
        gradient
            .stops
            .iter()
            .map(|stop| stop.offset)
            .filter(|o| (0.0..=1.0).contains(o)),
    );
    offsets.sort_by(|a, b| a.partial_cmp(b).unwrap());
    offsets.dedup_by(|a, b| (*a - *b).abs() < 1e-6);

    let rim = |offset: f32| {
        let angle = (from + 360.0 * offset).to_radians();
        (
            center.0 + radius * angle.sin(),
            center.1 - radius * angle.cos(),
        )
    };
    let point = |(x, y): (f32, f32)| Point::new(space.x(x), space.y(y));
    // the point at `t` of the way from `a` to `b`
    let between =
        |t: f32, a: (f32, f32), b: (f32, f32)| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);

    let mut mesh: Option<CoonsMesh<C>> = None;
    for pair in offsets.windows(2) {
        let (color_a, color_b) = colors_between(&gradient.stops, pair[0], pair[1]);
        let (rim_a, rim_b) = (rim(pair[0]), rim(pair[1]));
        // One sector is a patch with two straight sides along radii, the arc as its third side
        // and the center as a side of zero length. The two corners on a radius have the same
        // colour, so the colour does not change along the radius.
        let points = [
            point(center),
            point(between(1.0 / 3.0, center, rim_a)),
            point(between(2.0 / 3.0, center, rim_a)),
            point(rim_a),
            point(between(1.0 / 3.0, rim_a, rim_b)),
            point(between(2.0 / 3.0, rim_a, rim_b)),
            point(rim_b),
            point(between(2.0 / 3.0, center, rim_b)),
            point(between(1.0 / 3.0, center, rim_b)),
            point(center),
            point(center),
            point(center),
        ];
        let patch = Patch {
            points,
            colors: [
                to_color(color_a),
                to_color(color_a),
                to_color(color_b),
                to_color(color_b),
            ],
        };
        mesh = Some(match mesh {
            None => CoonsMesh::new(patch),
            Some(mesh) => mesh.patch(patch),
        });
    }
    let mesh = mesh.expect("there are at least two offsets");
    context
        .pdf_context
        .write_mesh_shading(&mesh)
        .map_err(|error| Error::new(ErrorKind::InvalidData, error.to_string()))
}

/// How the opacities of the stops of a gradient are painted.
pub(crate) enum StopAlpha {
    /// All stops are opaque.
    Opaque,
    /// All stops have the same opacity, which is that of the fill.
    Uniform(f32),
    /// The opacity changes along the gradient: it is a second gradient of gray levels that is the
    /// soft mask of the first (see [`apply_alpha_mask`]).
    Varying,
}

/// Decides how a gradient with stops of these opacities is painted. This, and [`apply_alpha_mask`],
/// are the only place that handles the transparency of gradients: the gradients of CSS and of SVG
/// both go through them. Transparency is not allowed in PDF/A-1.
pub(crate) fn stop_alpha(
    context: &lemon_pdf::DocumentContext<'_>,
    alphas: impl Iterator<Item = f32>,
) -> Result<StopAlpha, Error> {
    let (min, max) = alphas.fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), a| {
        (min.min(a), max.max(a))
    });
    if max - min >= 1e-4 {
        super::require_transparency(context, "a gradient with transparent colours")?;
        Ok(StopAlpha::Varying)
    } else if max < 1.0 {
        super::require_transparency(context, "a gradient with transparent colours")?;
        Ok(StopAlpha::Uniform(max))
    } else {
        Ok(StopAlpha::Opaque)
    }
}

/// Sets a luminosity soft mask in the graphics state, in the coordinates that are current, whose
/// form is `bbox` large and which `paint_alpha` fills with the opacities as gray levels. What is
/// painted afterwards is as opaque as the mask is bright. The caller saves the graphics state
/// before and restores it after.
pub(crate) fn apply_alpha_mask(
    context: &mut PageContext<'_, '_>,
    bbox: [Pt; 4],
    paint_alpha: impl FnOnce(&mut PageContext<'_, '_>) -> Result<(), Error>,
) -> Result<(), Error> {
    let mask = context.pdf_context.write_form(
        bbox,
        Some(TransparencyGroup::new(ColorSpace::DeviceGray)),
        paint_alpha,
    )?;
    context.apply_ext_gstate(ExtGState::new().with_soft_mask(SoftMask::luminosity(mask)))
}

/// Paints a shading over the current clip. `artifact` marks it as an artifact of the page, which
/// content in a form that is only a mask does not need.
fn paint_built(
    context: &mut PageContext<'_, '_>,
    built: Built,
    artifact: bool,
) -> Result<(), Error> {
    if artifact {
        context.content.begin_artifact(None)?;
    }
    context.content.save_graphics_state()?;
    if let Some([a, b, c, d, e, f]) = built.matrix {
        context
            .content
            .concatenate_matrix(Matrix::new(a, b, c, d, e, f))?;
    }
    let key = context.resources.add_shading(built.shading);
    context.content.paint_shading(&key)?;
    context.content.restore_graphics_state()?;
    if artifact {
        context.content.end_marked_content()?;
    }
    Ok(())
}

/// Paints `gradient` over the current clip, as tiles if it is a tile that repeats.
pub fn paint(
    context: &mut PageContext<'_, '_>,
    gradient: &Resolved,
    page_height: PixelLength,
) -> Result<(), Error> {
    let space = Space { page_height };
    if let Some(tiling) = &gradient.tiling {
        // One cell is a tile with its own origin in the lower left corner. The pattern matrix
        // places it in the page, the pattern then covers the page and is filled into the region.
        let (width, height) = tiling.size;
        let bbox = [
            Pt(0.0),
            Pt(0.0),
            Pt(space.length(width)),
            Pt(space.length(height)),
        ];
        let matrix = Matrix::new(
            1.0,
            0.0,
            0.0,
            1.0,
            space.x(tiling.origin.0),
            space.y(tiling.origin.1 + height),
        );
        let (x_step, y_step) = (
            Pt(space.length(tiling.step.0)),
            Pt(space.length(tiling.step.1)),
        );
        let cell_height = PixelLength(height);
        let pattern =
            context
                .pdf_context
                .write_tiling_pattern(bbox, x_step, y_step, matrix, |cell| {
                    super::set_device_defaults(cell)?;
                    paint_plain(cell, gradient, cell_height, false)
                })?;
        let key = context.resources.add_tiling_pattern(pattern);
        let region = tiling.region;
        context.content.begin_artifact(None)?;
        context
            .content
            .set_fill_color(ColorOperand::Pattern(&key))?;
        context.content.rect(
            Pt(space.x(region.x)),
            Pt(space.y(region.y + region.height)),
            Pt(space.length(region.width)),
            Pt(space.length(region.height)),
        )?;
        context.content.fill_path()?;
        return context.content.end_marked_content();
    }
    if gradient.clip {
        let paint = gradient.paint;
        context.content.save_graphics_state()?;
        context.content.rect(
            Pt(space.x(paint.x)),
            Pt(space.y(paint.y + paint.height)),
            Pt(space.length(paint.width)),
            Pt(space.length(paint.height)),
        )?;
        context.content.clip(FillRule::NonZero)?;
        context.content.end_path()?;
        paint_plain(context, gradient, page_height, true)?;
        return context.content.restore_graphics_state();
    }
    paint_plain(context, gradient, page_height, true)
}

fn paint_plain(
    context: &mut PageContext<'_, '_>,
    gradient: &Resolved,
    page_height: PixelLength,
    artifact: bool,
) -> Result<(), Error> {
    let space = Space { page_height };
    // The colours of a gradient with one that sRGB cannot hold are in the ICC space of the wide colours
    // (the channels of the stops are the extended sRGB ones; the stops are close enough for the shading to
    // interpolate in that space). A conic gradient is a mesh with device colours: it is clipped to sRGB.
    let mut wide =
        gradient.has_wide_colors() && !matches!(gradient.geometry, Geometry::Conic { .. });
    if wide && super::pdfa1_active(&context.pdf_context) {
        // the ICC space of the wide colours is a profile of version 4, which PDF/A-1 does not allow
        log::warn!(
            "the wide-gamut colours of a gradient are clipped to sRGB: PDF/A-1 does not allow ICC profiles of version 4"
        );
        wide = false;
    }
    let profile = if wide {
        Some(super::wide_color_space(context)?)
    } else {
        None
    };
    let mut color = build(context, space, gradient, |c| {
        if wide {
            let xyz = PaintColor::xyz_of_extended_srgb([c[0], c[1], c[2]]).map(f64::from);
            let [r, g, b] = super::rec2020_gamma24_components(xyz);
            Rgb(r, g, b)
        } else {
            let channel = |value: f32| f64::from(value.clamp(0.0, 1.0));
            Rgb(channel(c[0]), channel(c[1]), channel(c[2]))
        }
    })?;
    if let Some(profile) = profile {
        color.shading = match color.shading {
            Shading::Axial(shading) => Shading::Axial(shading.with_icc_profile(profile)),
            Shading::Radial(shading) => Shading::Radial(shading.with_icc_profile(profile)),
            other => other,
        };
    }
    match stop_alpha(
        &context.pdf_context,
        gradient.stops.iter().map(|stop| stop.color[3]),
    )? {
        StopAlpha::Opaque => {}
        StopAlpha::Uniform(alpha) => context.apply_ext_gstate(
            lemon_pdf::graphics_state::ExtGState::new().with_fill_alpha(f64::from(alpha)),
        )?,
        StopAlpha::Varying => {
            // The opacities are a second gradient, of gray levels, which is the soft mask. It
            // covers the box that the gradient is painted into.
            let paint = gradient.paint;
            let bbox = [
                Pt(space.x(paint.x)),
                Pt(space.y(paint.y + paint.height)),
                Pt(space.x(paint.x + paint.width)),
                Pt(space.y(paint.y)),
            ];
            apply_alpha_mask(context, bbox, |form| {
                let alpha = build(form, space, gradient, |c| Gray(f64::from(c[3])))?;
                paint_built(form, alpha, false)
            })?;
        }
    }
    paint_built(context, color, artifact)
}

pub(super) fn blend_mode(mode: BlendMode) -> lemon_pdf::graphics_state::BlendMode {
    use lemon_pdf::graphics_state::BlendMode as Pdf;
    match mode {
        BlendMode::Normal => Pdf::Normal,
        BlendMode::Multiply => Pdf::Multiply,
        BlendMode::Screen => Pdf::Screen,
        BlendMode::Overlay => Pdf::Overlay,
        BlendMode::Darken => Pdf::Darken,
        BlendMode::Lighten => Pdf::Lighten,
        BlendMode::ColorDodge => Pdf::ColorDodge,
        BlendMode::ColorBurn => Pdf::ColorBurn,
        BlendMode::HardLight => Pdf::HardLight,
        BlendMode::SoftLight => Pdf::SoftLight,
        BlendMode::Difference => Pdf::Difference,
        BlendMode::Exclusion => Pdf::Exclusion,
        BlendMode::Hue => Pdf::Hue,
        BlendMode::Saturation => Pdf::Saturation,
        BlendMode::Color => Pdf::Color,
        BlendMode::Luminosity => Pdf::Luminosity,
    }
}

/// Paints the background colour and the gradient layers of `group` into an isolated
/// transparency group, so that the layers blend with each other and not with the page, and
/// draws the group.
pub fn paint_blend_group(
    context: &mut PageContext<'_, '_>,
    group: &BlendGroup,
    page_height: PixelLength,
) -> Result<(), Error> {
    let space = Space { page_height };
    let rect = group.bbox;
    let bbox = [
        Pt(space.x(rect.x.to_px())),
        Pt(space.y(rect.y.to_px() + rect.height.to_px())),
        Pt(space.x(rect.x.to_px() + rect.width.to_px())),
        Pt(space.y(rect.y.to_px())),
    ];
    super::require_transparency(
        &context.pdf_context,
        "`background-blend-mode` (a layer with a blend mode)",
    )?;
    let form = context.pdf_context.write_form(
        bbox,
        Some(TransparencyGroup::new(ColorSpace::DeviceRGB)),
        |form| {
            super::set_device_defaults(form)?;
            form.content.save_graphics_state()?;
            super::emit_path(form, &group.clip, page_height)?;
            form.content.clip(FillRule::NonZero)?;
            form.content.end_path()?;
            let color = group.color;
            if color.alpha() != 0 {
                let channel = |value: u8| f64::from(value) / 255.0;
                super::set_fill_color(form, color)?;
                if color.alpha() != 255 {
                    form.apply_ext_gstate(
                        lemon_pdf::graphics_state::ExtGState::new()
                            .with_fill_alpha(channel(color.alpha())),
                    )?;
                }
                super::emit_path(form, &group.clip, page_height)?;
                form.content.fill_path()?;
            }
            for layer in &group.layers {
                form.content.save_graphics_state()?;
                form.apply_ext_gstate(
                    lemon_pdf::graphics_state::ExtGState::new()
                        .with_blend_mode(blend_mode(layer.blend)),
                )?;
                paint(form, &layer.gradient, page_height)?;
                form.content.restore_graphics_state()?;
            }
            form.content.restore_graphics_state()
        },
    )?;
    let key = context.resources.add_xobject(form);
    context.content.paint_xobject(&key)
}
