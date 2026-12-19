//! Paint laid-out document pages into an AnyRender scene.

use std::collections::{BTreeSet, HashMap};
use std::io::Cursor;
use std::sync::Arc;

use anyrender::{AntiAliasing, Glyph, MaskMode, PaintScene};
use image::{ColorType, DynamicImage, ImageDecoder, ImageFormat as BitmapFormat, ImageReader};
use kurbo::{Affine, BezPath, Cap, Join, Point, Rect, Shape, Stroke, Vec2};
use peniko::{
    Blob, Color, ColorStop, Fill, FontData, Gradient, ImageAlphaType, ImageBrush, ImageData,
    ImageFormat, InterpolationAlphaSpace, Mix,
};

mod glyph;

use crate::display_list::text::{PositionedGlyph, PositionedGlyphRuns};
use crate::display_list::{
    BlendGroup, ColorGlyphItem, DisplayItem, DrawingMask, PathSegment, PrintPage, Rect as PageRect,
    Subscene,
};
use crate::engine::{Error, Result};
use crate::image::LoadedImage;
use crate::layout::FontMap;
use crate::layout::components::Paragraph;
use crate::style::properties::computed::PaintColor;
use crate::style::properties::gradient::{Geometry, Resolved, Tiling};
use crate::style::properties::specified::BlendMode as CssBlendMode;

// An RGBA image at this limit uses 64 MiB before allocating renderer buffers.
pub(crate) const MAX_PIXELS: u64 = 16 * 1024 * 1024;

/// Append a page to a scene. Pass the font map from the page's `PrintPages`.
///
/// Page coordinates are CSS pixels with the origin at the top left. The transform
/// maps those coordinates into the scene. Existing scene content is preserved.
///
/// Returns an error if decoding an image fails or if the display list has unbalanced
/// graphics state. Commands already appended to the scene are retained.
pub fn paint_page(
    page: &PrintPage,
    scene: &mut impl PaintScene,
    fonts: &FontMap,
    transform: Affine,
) -> Result<()> {
    paint_drawing(&page.display_list, scene, fonts, transform, None)
}

pub(crate) fn paint_drawing(
    drawing: &crate::display_list::Drawing,
    scene: &mut impl PaintScene,
    fonts: &FontMap,
    transform: Affine,
    #[cfg_attr(not(feature = "png-output"), allow(unused_variables))] cpu_target: Option<Rect>,
) -> Result<()> {
    let mut painter = Painter {
        scene,
        #[cfg(feature = "png-output")]
        cpu_target,
        fonts,
        font_data: HashMap::new(),
        glyphs: Vec::new(),
        images: HashMap::new(),
        unsupported: BTreeSet::new(),
    };
    painter.paint(drawing.items(), transform)?;
    for item in painter.unsupported {
        log::warn!("AnyRender output skipped {item}");
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct PaintState {
    transform: Affine,
    fill: PaintColor,
    stroke: PaintColor,
    clips: usize,
}

struct Painter<'a, S> {
    scene: &'a mut S,
    #[cfg(feature = "png-output")]
    cpu_target: Option<Rect>,
    fonts: &'a FontMap,
    font_data: HashMap<crate::layout::text::font::FontName, FontData>,
    glyphs: Vec<PositionedGlyph>,
    images: HashMap<*const LoadedImage, ImageBrush>,
    unsupported: BTreeSet<&'static str>,
}

impl<S: PaintScene> Painter<'_, S> {
    fn paint<'a>(
        &mut self,
        items: impl Iterator<Item = &'a DisplayItem>,
        transform: Affine,
    ) -> Result<()> {
        let mut state = PaintState {
            transform,
            fill: PaintColor::srgb(0, 0, 0, 255),
            stroke: PaintColor::srgb(0, 0, 0, 255),
            clips: 0,
        };
        let mut saved: Vec<(PaintState, bool, Option<&DrawingMask>)> = Vec::new();

        let result = (|| {
            let mut items = items.peekable();
            while let Some(item) = items.next() {
                match item {
                    DisplayItem::Push => saved.push((state, false, None)),
                    DisplayItem::Pop | DisplayItem::EndGroup => {
                        let group = matches!(item, DisplayItem::EndGroup);
                        let Some(&(previous, saved_group, mask)) = saved.last() else {
                            return Err(Error::Render("unmatched display-list restore".into()));
                        };
                        if group != saved_group {
                            return Err(Error::Render("mismatched display-list restore".into()));
                        }
                        saved.pop();
                        for _ in previous.clips..state.clips {
                            self.scene.pop_layer();
                        }
                        state = previous;
                        if group {
                            let result = if let Some(mask) = mask {
                                self.paint_mask(mask, state.transform)
                            } else {
                                Ok(())
                            };
                            self.scene.pop_layer();
                            result?;
                        }
                    }
                    DisplayItem::Translate(x, y) => {
                        state.transform *=
                            Affine::translate((f64::from(x.to_px()), f64::from(y.to_px())));
                    }
                    DisplayItem::Transform(matrix) => {
                        state.transform *= Affine::new(matrix.map(f64::from));
                    }
                    DisplayItem::Color(fill) => state.fill = *fill,
                    DisplayItem::StrokeColor(stroke) => state.stroke = *stroke,
                    &DisplayItem::PathPaint {
                        color,
                        opacity,
                        stroke,
                    } => {
                        let color = color.with_alpha((opacity * 255.0).round() as u8);
                        if stroke {
                            state.stroke = color;
                        } else {
                            state.fill = color;
                        }
                    }
                    DisplayItem::FilledRect(bounds) => {
                        self.scene.fill(
                            Fill::NonZero,
                            state.transform,
                            color(state.fill),
                            None,
                            &rect(*bounds),
                            AntiAliasing::Enabled,
                        );
                    }
                    DisplayItem::FillPath { path, even_odd } => {
                        self.scene.fill(
                            fill_rule(*even_odd),
                            state.transform,
                            color(state.fill),
                            None,
                            &bezier(path),
                            AntiAliasing::Enabled,
                        );
                    }
                    DisplayItem::ClipPath { path, even_odd } => {
                        self.scene.push_clip_layer(
                            fill_rule(*even_odd),
                            state.transform,
                            &bezier(path),
                        );
                        state.clips += 1;
                    }
                    DisplayItem::StrokePath { path, style } => {
                        let stroke = path_stroke(style);
                        self.scene.stroke(
                            &stroke,
                            state.transform,
                            color(state.stroke),
                            None,
                            &bezier(path),
                            AntiAliasing::Enabled,
                        );
                    }
                    DisplayItem::LineString { points, line_width } => {
                        if let Some((first, rest)) = points.split_first() {
                            let mut path = BezPath::new();
                            path.move_to(point(*first));
                            for next in rest {
                                path.line_to(point(*next));
                            }
                            self.scene.stroke(
                                &Stroke::new(f64::from(line_width.to_px())),
                                state.transform,
                                color(state.stroke),
                                None,
                                &path,
                                AntiAliasing::Enabled,
                            );
                        }
                    }
                    DisplayItem::BeginGroup {
                        opacity,
                        bbox,
                        blend,
                        mask,
                        ..
                    } => {
                        saved.push((state, true, mask.as_deref()));
                        self.scene.push_layer(
                            Fill::NonZero,
                            mix(*blend),
                            *opacity,
                            state.transform,
                            &rect(*bbox),
                            None,
                            None,
                        );
                    }
                    DisplayItem::Paragraph(paragraph) => {
                        let mut overlays = Vec::new();
                        while let Some(DisplayItem::ColorGlyph(glyph)) = items.peek() {
                            overlays.push(glyph.as_ref());
                            items.next();
                        }
                        self.paragraph(paragraph, &mut state, &overlays)?;
                        for glyph in overlays {
                            self.color_glyph(glyph, state.transform)?;
                        }
                    }
                    DisplayItem::GouraudMesh(mesh) => self.gouraud_mesh(mesh, state.transform),
                    DisplayItem::VectorText(span) => self.vector_text(span, state.transform)?,
                    DisplayItem::ColorGlyph(glyph) => self.color_glyph(glyph, state.transform)?,
                    DisplayItem::Image { rect, image } => {
                        self.image(*rect, image, state.transform)?
                    }
                    DisplayItem::DrawSubscene {
                        scene,
                        transform,
                        clip,
                    } => self.subscene(scene, *transform, *clip, state.transform)?,
                    DisplayItem::TilePattern {
                        tile,
                        bounds,
                        opacity,
                    } => self.tile_pattern(tile, *bounds, *opacity, state.transform)?,
                    DisplayItem::Gradient(gradient) => self.gradient(gradient, state.transform),
                    DisplayItem::BlendGroup(group) => self.blend_group(group, state.transform),
                }
            }
            if !saved.is_empty() {
                return Err(Error::Render("unclosed display-list graphics state".into()));
            }
            Ok(())
        })();
        // Restore the caller's layer stack even if painting stopped at an invalid image.
        let groups = saved.iter().filter(|(_, group, _)| *group).count();
        for _ in 0..state.clips + groups {
            self.scene.pop_layer();
        }
        result
    }

    fn paint_mask(&mut self, mask: &DrawingMask, transform: Affine) -> Result<()> {
        let bounds = rect(mask.bounds);
        // AnyRender's Vello CPU adapter currently treats luminance masks as alpha masks.
        // Rasterize the mask in device space and submit its luminance as alpha on that backend.
        #[cfg(feature = "png-output")]
        if let Some(target) = self.cpu_target.filter(|_| mask.luminance) {
            let device = transform.transform_rect_bbox(bounds);
            let area = Rect::new(
                device.x0.floor(),
                device.y0.floor(),
                device.x1.ceil(),
                device.y1.ceil(),
            )
            .intersect(target);
            self.scene
                .push_mask_layer(Fill::NonZero, MaskMode::Alpha, transform, &bounds);
            let result = if area.width() > 0.0 && area.height() > 0.0 {
                crate::raster::luminance_mask(&mask.drawing, self.fonts, transform, area).map(
                    |brush| {
                        let placement = Affine::translate((area.x0, area.y0));
                        self.scene.fill(
                            Fill::NonZero,
                            Affine::IDENTITY,
                            brush.as_ref(),
                            Some(placement),
                            &area,
                            AntiAliasing::Enabled,
                        );
                    },
                )
            } else {
                Ok(())
            };
            self.scene.pop_layer();
            return result;
        }

        let mode = if mask.luminance {
            MaskMode::Luminance
        } else {
            MaskMode::Alpha
        };
        self.scene
            .push_mask_layer(Fill::NonZero, mode, transform, &bounds);
        let result = self.paint(mask.drawing.items(), transform);
        self.scene.pop_layer();
        result
    }

    fn paragraph(
        &mut self,
        paragraph: &Paragraph,
        state: &mut PaintState,
        overlays: &[&ColorGlyphItem],
    ) -> Result<()> {
        let mut runs = PositionedGlyphRuns::new(paragraph, self.fonts, state.fill);
        let mut outlines = Vec::new();
        while let Some(run) = runs.next_run(&mut self.glyphs) {
            let run_transform = Affine::new(run.transform);
            let transform = state.transform * run_transform;
            let foreground = color(run.color);
            let bitmaps = run
                .font
                .face
                .bitmap_strikes_with(read_fonts::model::glyph::GlyphSourceOrder::COLOR_BITMAPS);
            outlines.clear();
            for positioned in run.glyphs {
                let glyph = Glyph {
                    id: positioned.id.0,
                    x: positioned.x.to_px(),
                    y: positioned.y.to_px(),
                };
                let origin = Point::new(f64::from(glyph.x), f64::from(glyph.y));
                let placement = transform * Affine::translate(origin.to_vec2());
                let id = read_fonts::types::GlyphId::new(glyph.id);
                if run.font.is_color_glyph(positioned.id) {
                    // Layout retains the text glyph in the run for PDF semantics and also
                    // emits an overlay for its paint. Use the overlay at matching positions.
                    let page_origin = run_transform * origin;
                    if overlays.iter().any(|item| {
                        *item.font == *run.font_name
                            && item.glyph == positioned.id
                            && item.size == run.font_size
                            && point(item.origin).distance(page_origin) < 0.01
                    }) || glyph::colr(
                        self.scene,
                        run.font,
                        id,
                        run.font_size.to_px(),
                        foreground,
                        placement,
                    ) {
                        continue;
                    }
                }
                if let Some(bitmap) = bitmaps.select_bitmap(id, Some(run.font_size.to_px())) {
                    if glyph::bitmap(
                        self.scene,
                        run.font,
                        bitmap,
                        run.font_size.to_px(),
                        placement,
                    )? {
                        continue;
                    }
                }
                outlines.push(glyph);
            }
            if !outlines.is_empty() {
                let data = self
                    .font_data
                    .entry(run.font_name.into())
                    .or_insert_with(|| {
                        FontData::new(Blob::new(run.font.data.clone()), run.font.index)
                    });
                self.scene.draw_glyphs(
                    data,
                    run.font_size.to_px(),
                    false,
                    &[],
                    Vec2::ZERO,
                    Fill::NonZero,
                    foreground,
                    1.0,
                    transform,
                    None,
                    outlines.iter().copied(),
                    AntiAliasing::Enabled,
                );
            }
        }
        if runs.saw_word_spacing() {
            self.unsupported.insert("text word-spacing operators");
        }
        state.fill = runs.color();
        Ok(())
    }

    fn gouraud_mesh(&mut self, mesh: &usvg::GouraudMesh, transform: Affine) {
        let bounds = mesh
            .triangles
            .iter()
            .flat_map(|triangle| triangle.points)
            .map(|p| Point::new(f64::from(p.x), f64::from(p.y)))
            .fold(
                Rect::new(
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ),
                |bounds, p| {
                    Rect::new(
                        bounds.x0.min(p.x),
                        bounds.y0.min(p.y),
                        bounds.x1.max(p.x),
                        bounds.y1.max(p.y),
                    )
                },
            );
        if !bounds.is_finite() || bounds.width() <= 0.0 || bounds.height() <= 0.0 {
            return;
        }
        let [a, b, c, d, ..] = transform.as_coeffs();
        let width = (bounds.width() * a.hypot(b)).ceil().clamp(1.0, 4096.0) as u32;
        let height = (bounds.height() * c.hypot(d)).ceil().clamp(1.0, 4096.0) as u32;
        let x_scale = f64::from(width) / bounds.width();
        let y_scale = f64::from(height) / bounds.height();
        let mut pixels = vec![0_u8; width as usize * height as usize * 4];
        for triangle in &mesh.triangles {
            let [a, b, c] = triangle.points.map(|p| {
                Point::new(
                    (f64::from(p.x) - bounds.x0) * x_scale,
                    (f64::from(p.y) - bounds.y0) * y_scale,
                )
            });
            let area = (b - a).cross(c - a);
            if area == 0.0 {
                continue;
            }
            let left = a.x.min(b.x).min(c.x).floor() as u32;
            let right = (a.x.max(b.x).max(c.x).ceil() as u32).min(width);
            let top = a.y.min(b.y).min(c.y).floor() as u32;
            let bottom = (a.y.max(b.y).max(c.y).ceil() as u32).min(height);
            for y in top..bottom {
                for x in left..right {
                    let p = Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5);
                    let u = (b - p).cross(c - p) / area;
                    let v = (c - p).cross(a - p) / area;
                    let w = 1.0 - u - v;
                    if u >= -1e-8 && v >= -1e-8 && w >= -1e-8 {
                        let offset = (y as usize * width as usize + x as usize) * 4;
                        for channel in 0..3 {
                            let [a, b, c] = triangle.colors.map(|color| f64::from(color[channel]));
                            pixels[offset + channel] =
                                ((a * u + b * v + c * w) * 255.0).round() as u8;
                        }
                        pixels[offset + 3] = 255;
                    }
                }
            }
        }
        let brush = ImageBrush::new(ImageData {
            data: Blob::new(Arc::new(pixels)),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width,
            height,
        });
        let placement = Affine::translate((bounds.x0, bounds.y0))
            * Affine::scale_non_uniform(1.0 / x_scale, 1.0 / y_scale);
        self.scene.fill(
            Fill::NonZero,
            transform,
            brush.as_ref(),
            Some(placement),
            &bounds,
            AntiAliasing::Enabled,
        );
    }

    fn vector_text(
        &mut self,
        span: &crate::display_list::VectorText,
        transform: Affine,
    ) -> Result<()> {
        for stroke in if span.stroke_first {
            [true, false]
        } else {
            [false, true]
        } {
            if stroke && span.color_glyphs_only {
                continue;
            }
            let style = if stroke {
                span.stroke.as_ref().map(|(_, _, style)| path_stroke(style))
            } else {
                None
            };
            let ink = if stroke {
                span.stroke
                    .as_ref()
                    .map(|&(color, opacity, _)| (color, opacity))
            } else {
                span.fill
            };
            let Some((ink, opacity)) = ink else { continue };
            let foreground = color(ink);
            for item in &span.glyphs {
                let transform = transform * Affine::new(item.transform.map(f64::from));
                let font = &item.font;
                let id = read_fonts::types::GlyphId::new(item.id.0);
                if !stroke
                    && font.is_color_glyph(item.id)
                    && glyph::colr(
                        self.scene,
                        font,
                        id,
                        span.size.to_px(),
                        foreground,
                        transform,
                    )
                {
                    continue;
                }
                if span.color_glyphs_only {
                    continue;
                }
                let data = self
                    .font_data
                    .entry(font.postscript_name.clone())
                    .or_insert_with(|| FontData::new(Blob::new(font.data.clone()), font.index));
                let style = style
                    .as_ref()
                    .map_or_else(|| Fill::NonZero.into(), peniko::StyleRef::from);
                self.scene.draw_glyphs(
                    data,
                    span.size.to_px(),
                    false,
                    &[],
                    Vec2::ZERO,
                    style,
                    foreground,
                    opacity,
                    transform,
                    None,
                    std::iter::once(Glyph {
                        id: item.id.0,
                        x: 0.0,
                        y: 0.0,
                    }),
                    AntiAliasing::Enabled,
                );
            }
        }
        Ok(())
    }

    fn color_glyph(&mut self, item: &ColorGlyphItem, transform: Affine) -> Result<()> {
        let Some(font) = self.fonts.get(&item.font) else {
            return Ok(());
        };
        let id = read_fonts::types::GlyphId::new(item.glyph.0);
        let transform = transform * Affine::translate(point(item.origin).to_vec2());
        if !glyph::colr(
            self.scene,
            font,
            id,
            item.size.to_px(),
            color(item.color),
            transform,
        ) {
            let bitmaps = font
                .face
                .bitmap_strikes_with(read_fonts::model::glyph::GlyphSourceOrder::COLOR_BITMAPS);
            if let Some(bitmap) = bitmaps.select_bitmap(id, Some(item.size.to_px())) {
                glyph::bitmap(self.scene, font, bitmap, item.size.to_px(), transform)?;
            }
        }
        Ok(())
    }

    fn gradient(&mut self, gradient: &Resolved, to_device: Affine) {
        let point = |(x, y): (f32, f32)| Point::new(f64::from(x), f64::from(y));
        let (mut brush, transform) = match gradient.geometry {
            Geometry::Linear { start, end } => (
                Gradient::new_linear(point(start), point(end)),
                Affine::IDENTITY,
            ),
            Geometry::Radial { center, radius } => (
                Gradient::new_radial(Point::ORIGIN, 1.0),
                Affine::translate(point(center).to_vec2())
                    * Affine::scale_non_uniform(f64::from(radius.0), f64::from(radius.1)),
            ),
            Geometry::FocalRadial {
                start,
                start_radius,
                end,
                end_radius,
            } => (
                Gradient::new_two_point_radial(point(start), start_radius, point(end), end_radius),
                Affine::IDENTITY,
            ),
            Geometry::Conic { center, from, .. } => (
                Gradient::new_sweep(Point::ORIGIN, 0.0, std::f32::consts::TAU),
                // CSS starts at the top, while a Vello sweep starts on the positive x axis.
                Affine::translate(point(center).to_vec2())
                    * Affine::rotate(f64::from(from).to_radians() - std::f64::consts::FRAC_PI_2),
            ),
        };
        brush.stops.extend(gradient.stops.iter().map(|stop| {
            ColorStop::from((stop.offset, {
                // (a stop outside of sRGB is gamut mapped, as a colour is, and not clipped)
                let [r, g, b, alpha] = stop.color;
                let [r, g, b] = crate::style::properties::color::gamut_map_encoded([r, g, b]);
                Color::new([r, g, b, alpha.clamp(0.0, 1.0)])
            }))
        }));
        // CSS interpolation has already been converted into stops for a straight sRGB ramp.
        let brush = brush.with_interpolation_alpha_space(InterpolationAlphaSpace::Unpremultiplied);
        let area = gradient.paint;
        let mut bounds = Rect::new(
            f64::from(area.x),
            f64::from(area.y),
            f64::from(area.x + area.width),
            f64::from(area.y + area.height),
        );
        // A tile of a repeated gradient grows by half a device pixel only, which its neighbours
        // fill up: the edges that they share don't let the layers below show through.
        let grow = if gradient.clip {
            0.0
        } else if gradient.tiling.is_some() {
            0.5
        } else {
            1.0
        };
        if grow > 0.0 {
            // Give the clip path sole responsibility for antialiasing the outline.
            let [a, b, c, d, ..] = to_device.inverse().as_coeffs();
            let padded = bounds.inflate((a.abs() + c.abs()) * grow, (b.abs() + d.abs()) * grow);
            if padded.is_finite() {
                bounds = padded;
            }
        }
        if let Some(tiling) = &gradient.tiling {
            self.tiled_gradient(tiling, &brush, transform, to_device, bounds);
            return;
        }
        self.scene.fill(
            Fill::NonZero,
            to_device,
            &brush,
            Some(transform),
            &bounds,
            AntiAliasing::Enabled,
        );
    }

    /// Paints a gradient that repeats as tiles: each tile shows the same gradient, starting at
    /// the tile's top left corner. `tile` is the gradient's box around the origin.
    fn tiled_gradient(
        &mut self,
        tiling: &Tiling,
        brush: &Gradient,
        brush_transform: Affine,
        to_device: Affine,
        tile: Rect,
    ) {
        let Tiling {
            origin,
            size,
            step,
            region,
        } = tiling;
        let region = Rect::new(
            f64::from(region.x),
            f64::from(region.y),
            f64::from(region.x + region.width),
            f64::from(region.y + region.height),
        );
        if !region.is_finite() {
            return;
        }
        let (width, height) = (f64::from(size.0), f64::from(size.1));
        let (step_x, step_y) = (f64::from(step.0), f64::from(step.1));
        let columns = ((region.x0 - f64::from(origin.0) - width) / step_x).floor() as i64 + 1
            ..((region.x1 - f64::from(origin.0)) / step_x).ceil() as i64;
        let rows = ((region.y0 - f64::from(origin.1) - height) / step_y).floor() as i64 + 1
            ..((region.y1 - f64::from(origin.1)) / step_y).ceil() as i64;
        let count = columns
            .end
            .saturating_sub(columns.start)
            .saturating_mul(rows.end.saturating_sub(rows.start));
        if count > 16_384 {
            self.unsupported
                .insert("tiled gradient backgrounds with more than 16,384 tiles");
            return;
        }
        let origins: Vec<_> = rows
            .clone()
            .flat_map(|row| {
                columns.clone().map(move |column| {
                    (
                        f64::from(origin.0) + column as f64 * step_x,
                        f64::from(origin.1) + row as f64 * step_y,
                    )
                })
            })
            .collect();
        // The grown fills stay inside their tiles: the gaps between the tiles of a `space`
        // repeat and the region around them are not painted.
        let mut cells = BezPath::new();
        for &(x, y) in &origins {
            cells.extend(Rect::new(x, y, x + width, y + height).to_path(1e-3));
        }
        self.scene
            .push_clip_layer(Fill::NonZero, to_device, &region);
        self.scene.push_clip_layer(Fill::NonZero, to_device, &cells);
        for &(x, y) in &origins {
            self.scene.fill(
                Fill::NonZero,
                to_device * Affine::translate((x, y)),
                brush,
                Some(brush_transform),
                &tile,
                AntiAliasing::Enabled,
            );
        }
        self.scene.pop_layer();
        self.scene.pop_layer();
    }

    fn image(&mut self, bounds: PageRect, image: &LoadedImage, transform: Affine) -> Result<()> {
        let raster = match image {
            LoadedImage::Raster(raster) => raster,
            LoadedImage::Svg(_) => {
                self.unsupported
                    .insert("SVG images without a prepared subscene");
                return Ok(());
            }
        };
        let format = crate::image::bitmap_format(&raster.data).unwrap_or(BitmapFormat::Jpeg);
        let brush = match self.images.entry(image) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(decode_bitmap(&raster.data, format)?)
            }
        };
        let bounds = rect(bounds);
        let brush_transform = Affine::translate((bounds.x0, bounds.y0))
            * Affine::scale_non_uniform(
                bounds.width() / f64::from(brush.image.width),
                bounds.height() / f64::from(brush.image.height),
            );
        self.scene.fill(
            Fill::NonZero,
            transform,
            brush.as_ref(),
            Some(brush_transform),
            &bounds,
            AntiAliasing::Enabled,
        );
        Ok(())
    }

    fn blend_group(&mut self, group: &BlendGroup, transform: Affine) {
        let clip = bezier(&group.clip);
        self.scene.push_layer(
            Fill::NonZero,
            Mix::Normal,
            1.0,
            transform,
            &clip,
            None,
            None,
        );
        let bounds = rect(group.bbox);
        self.scene.fill(
            Fill::NonZero,
            transform,
            color(group.color),
            None,
            &bounds,
            AntiAliasing::Enabled,
        );
        for layer in &group.layers {
            let mode = mix(layer.blend);
            if mode != Mix::Normal {
                self.scene
                    .push_layer(Fill::NonZero, mode, 1.0, transform, &bounds, None, None);
            }
            self.gradient(&layer.gradient, transform);
            if mode != Mix::Normal {
                self.scene.pop_layer();
            }
        }
        self.scene.pop_layer();
    }

    fn tile_pattern(
        &mut self,
        tile: &Subscene,
        bounds: PageRect,
        opacity: f32,
        transform: Affine,
    ) -> Result<()> {
        let (width, height) = (
            f64::from(tile.width.to_px()),
            f64::from(tile.height.to_px()),
        );
        let bounds = rect(bounds);
        let x = (bounds.x0 / width).floor() as i32..(bounds.x1 / width).ceil() as i32;
        let y = (bounds.y0 / height).floor() as i32..(bounds.y1 / height).ceil() as i32;
        let columns = i64::from(x.end) - i64::from(x.start);
        let rows = i64::from(y.end) - i64::from(y.start);
        if columns.saturating_mul(rows) > 16_384 {
            self.unsupported
                .insert("SVG patterns with more than 16,384 visible tiles");
            return Ok(());
        }
        self.scene.push_layer(
            Fill::NonZero,
            Mix::Normal,
            opacity,
            transform,
            &bounds,
            None,
            None,
        );
        let result = (|| {
            let cell = Rect::new(0.0, 0.0, width, height);
            for row in y {
                for column in x.clone() {
                    let transform = transform
                        * Affine::translate((f64::from(column) * width, f64::from(row) * height));
                    self.scene.push_clip_layer(Fill::NonZero, transform, &cell);
                    let result = self.paint(tile.drawing.items(), transform);
                    self.scene.pop_layer();
                    result?;
                }
            }
            Ok(())
        })();
        self.scene.pop_layer();
        result
    }

    fn subscene(
        &mut self,
        scene: &Subscene,
        transform: [f32; 6],
        clip: PageRect,
        parent: Affine,
    ) -> Result<()> {
        let to_page = parent * Affine::new(transform.map(f64::from));
        self.scene
            .push_clip_layer(Fill::NonZero, parent, &rect(clip));
        self.scene.push_clip_layer(
            Fill::NonZero,
            to_page,
            &Rect::new(
                0.0,
                0.0,
                f64::from(scene.width.to_px()),
                f64::from(scene.height.to_px()),
            ),
        );
        let result = self.paint(scene.drawing.items(), to_page);
        self.scene.pop_layer();
        self.scene.pop_layer();
        result
    }
}

fn path_stroke(style: &crate::display_list::PathStroke) -> Stroke {
    let cap = match style.cap {
        usvg::LineCap::Butt => Cap::Butt,
        usvg::LineCap::Round => Cap::Round,
        usvg::LineCap::Square => Cap::Square,
    };
    let join = match style.join {
        usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => Join::Miter,
        usvg::LineJoin::Round => Join::Round,
        usvg::LineJoin::Bevel => Join::Bevel,
    };
    Stroke {
        start_cap: cap,
        end_cap: cap,
        join,
        miter_limit: f64::from(style.miter_limit),
        ..Stroke::new(f64::from(style.width.to_px()))
    }
    .with_dashes(
        f64::from(style.dash_offset),
        style.dashes.iter().copied().map(f64::from),
    )
}

fn color(value: PaintColor) -> Color {
    let c = value.map_to_srgb();
    Color::from_rgba8(c.red, c.green, c.blue, c.alpha)
}

fn rect(bounds: PageRect) -> Rect {
    Rect::new(
        f64::from(bounds.x.to_px()),
        f64::from(bounds.y.to_px()),
        f64::from(bounds.xmax().to_px()),
        f64::from(bounds.ymax().to_px()),
    )
}

fn point(value: crate::display_list::Point) -> Point {
    Point::new(f64::from(value.x.to_px()), f64::from(value.y.to_px()))
}

fn fill_rule(even_odd: bool) -> Fill {
    if even_odd {
        Fill::EvenOdd
    } else {
        Fill::NonZero
    }
}

fn bezier(segments: &[PathSegment]) -> BezPath {
    let mut path = BezPath::new();
    for segment in segments {
        match *segment {
            PathSegment::MoveTo(p) => path.move_to(point(p)),
            PathSegment::LineTo(p) => path.line_to(point(p)),
            PathSegment::CurveTo(p1, p2, p3) => path.curve_to(point(p1), point(p2), point(p3)),
            PathSegment::Close => path.close_path(),
        }
    }
    path
}

fn decode_bitmap(data: &[u8], format: BitmapFormat) -> Result<ImageBrush> {
    let name = match format {
        BitmapFormat::Png => "PNG",
        BitmapFormat::Jpeg => "JPEG",
        BitmapFormat::Gif => "GIF",
        BitmapFormat::WebP => "WebP",
        _ => unreachable!("the painter only decodes PNG, JPEG, GIF and WebP"),
    };
    let decode_error = |error| Error::Render(format!("could not decode {name} image: {error}"));
    let decoder = ImageReader::with_format(Cursor::new(data), format)
        .into_decoder()
        .map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(Error::Render(format!(
            "{name} image exceeds the raster backend's size limit"
        )));
    }
    let is_16_bit = matches!(
        decoder.color_type(),
        ColorType::L16 | ColorType::La16 | ColorType::Rgb16 | ColorType::Rgba16
    );
    let image = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    let rgba = if is_16_bit {
        // Preserve the previous PNG decoder's high-byte conversion for 16-bit samples.
        image
            .into_rgba16()
            .into_raw()
            .into_iter()
            .map(|sample| (sample >> 8) as u8)
            .collect()
    } else {
        image.into_rgba8().into_raw()
    };
    Ok(ImageBrush::new(ImageData {
        data: Blob::new(Arc::new(rgba)),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width,
        height,
    }))
}

fn mix(mode: CssBlendMode) -> Mix {
    match mode {
        CssBlendMode::Normal => Mix::Normal,
        CssBlendMode::Multiply => Mix::Multiply,
        CssBlendMode::Screen => Mix::Screen,
        CssBlendMode::Overlay => Mix::Overlay,
        CssBlendMode::Darken => Mix::Darken,
        CssBlendMode::Lighten => Mix::Lighten,
        CssBlendMode::ColorDodge => Mix::ColorDodge,
        CssBlendMode::ColorBurn => Mix::ColorBurn,
        CssBlendMode::HardLight => Mix::HardLight,
        CssBlendMode::SoftLight => Mix::SoftLight,
        CssBlendMode::Difference => Mix::Difference,
        CssBlendMode::Exclusion => Mix::Exclusion,
        CssBlendMode::Hue => Mix::Hue,
        CssBlendMode::Saturation => Mix::Saturation,
        CssBlendMode::Color => Mix::Color,
        CssBlendMode::Luminosity => Mix::Luminosity,
    }
}
