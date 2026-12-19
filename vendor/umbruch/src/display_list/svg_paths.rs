//! Compiles SVG trees into reusable, backend-independent drawings.

use super::{
    DrawSurface, Drawing, DrawingMask, PathSegment, PathStroke, Point, Rect, Subscene, VectorGlyph,
    VectorText, rect_path,
};
use crate::style::properties::computed::{PaintColor, PixelLength};
use crate::style::properties::gradient::{BoxSize, Geometry, Resolved, ResolvedStop};
use crate::style::properties::specified::BlendMode;
use std::collections::HashMap;
use std::sync::Arc;
use usvg::tiny_skia_path::{self as skia, Transform};

pub(crate) type RasterImages = HashMap<Arc<Vec<u8>>, Option<Arc<crate::image::LoadedImage>>>;

pub(crate) fn scene(
    tree: &usvg::Tree,
    islands: &[Option<Arc<Subscene>>],
    fonts: &mut crate::layout::FontMap,
    raster_images: &mut RasterImages,
) -> Drawing {
    let mut items = DrawSurface::new();
    let mut resources = Resources {
        islands,
        fonts,
        glyph_fonts: HashMap::new(),
        masks: HashMap::new(),
        tiles: HashMap::new(),
        raster_images,
    };
    group(tree.root(), &mut items, 1.0, tree.fontdb(), &mut resources);
    items.finish()
}

pub(crate) fn transform(t: Transform) -> [f32; 6] {
    [t.sx, t.ky, t.kx, t.sy, t.tx, t.ty]
}

struct Resources<'a> {
    islands: &'a [Option<Arc<Subscene>>],
    fonts: &'a mut crate::layout::FontMap,
    glyph_fonts:
        HashMap<(*const usvg::fontdb::Database, usvg::fontdb::ID), Arc<crate::layout::text::Font>>,
    masks: HashMap<*const usvg::Mask, Arc<DrawingMask>>,
    tiles: HashMap<*const usvg::Pattern, Arc<Subscene>>,
    raster_images: &'a mut RasterImages,
}

fn group(
    group: &usvg::Group,
    items: &mut DrawSurface,
    inherited_opacity: f32,
    fontdb: &usvg::fontdb::Database,
    resources: &mut Resources<'_>,
) {
    if !group.filters().is_empty() {
        log::warn!("SVG: filters are not supported and are ignored");
    }
    let blend = blend_mode(group.blend_mode()).unwrap_or_else(|| {
        log::warn!("SVG: the blend mode `plus-lighter` is not supported");
        BlendMode::Normal
    });
    let opacity = group.opacity().get();
    if opacity == 0.0 {
        return;
    }

    let scoped = !group.transform().is_identity() || group.clip_path().is_some();
    if scoped {
        items.save();
    }
    if !group.transform().is_identity() {
        items.transform(transform(group.transform()));
    }
    if let Some(clip) = group.clip_path() {
        add_clip(clip, items);
    }

    // Only distribute opacity when each child is painted once and the children do not overlap.
    let mask = if let Some(mask) = group.mask() {
        Some(compile_mask(mask, fontdb, resources))
    } else {
        None
    };
    let flat = group.gouraud().is_none()
        && blend == BlendMode::Normal
        && (opacity < 1.0 || mask.is_some())
        && is_flat(group);
    let layer = blend != BlendMode::Normal || mask.is_some() || (opacity < 1.0 && !flat);
    if layer {
        let bounds = group
            .layer_bounding_box()
            .map(|bounds| rect(bounds.x(), bounds.y(), bounds.width(), bounds.height()))
            .or_else(|| group.gouraud().map(|mesh| mesh_bounds(mesh)));
        let Some(bounds) = bounds else {
            if scoped {
                items.restore();
            }
            return;
        };
        items.begin_composite_group(if flat { 1.0 } else { opacity }, bounds, blend, mask, flat);
    }
    let child_opacity = if flat {
        inherited_opacity * opacity
    } else {
        inherited_opacity
    };
    if !mesh(group, items) {
        for node in group.children() {
            match node {
                usvg::Node::Path(path) => add_path(path, items, child_opacity, fontdb, resources),
                usvg::Node::Group(child) => {
                    self::group(child, items, child_opacity, fontdb, resources)
                }
                usvg::Node::Image(image) => add_image(image, items, resources),
                usvg::Node::Foreign(foreign) => {
                    if let Some(scene) = resources
                        .islands
                        .get(foreign.handle() as usize)
                        .and_then(Option::as_ref)
                    {
                        let area = foreign.rect();
                        items.draw_subscene(
                            scene.clone(),
                            [1.0, 0.0, 0.0, 1.0, area.x(), area.y()],
                            rect(area.x(), area.y(), area.width(), area.height()),
                        );
                    } else {
                        log::warn!("SVG: the content of a foreignObject could not be laid out");
                    }
                }
                usvg::Node::Text(text) => add_text(text, items, fontdb, resources),
            }
        }
    }
    if layer {
        items.end_group();
    }
    if scoped {
        items.restore();
    }
}

fn mesh(group: &usvg::Group, items: &mut DrawSurface) -> bool {
    let Some(mesh) = group.gouraud() else {
        return false;
    };
    let Some(first) = mesh.triangles.first() else {
        return false;
    };
    let alpha = first.colors[0][3];
    if mesh.triangles.iter().any(|triangle| {
        triangle
            .colors
            .iter()
            .any(|color| (color[3] - alpha).abs() > 1.0 / 512.0)
    }) {
        log::warn!(
            "SVG: a Gouraud mesh with an alpha that changes between the vertices is drawn with flat triangles"
        );
        return false;
    }
    if alpha > 0.0 {
        if alpha < 1.0 {
            items.begin_group(alpha, mesh_bounds(mesh));
        }
        items.gouraud_mesh(mesh.clone());
        if alpha < 1.0 {
            items.end_group();
        }
    }
    true
}

fn mesh_bounds(mesh: &usvg::GouraudMesh) -> Rect {
    let mut min = (f32::INFINITY, f32::INFINITY);
    let mut max = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for point in mesh.triangles.iter().flat_map(|triangle| triangle.points) {
        min = (min.0.min(point.x), min.1.min(point.y));
        max = (max.0.max(point.x), max.1.max(point.y));
    }
    rect(min.0, min.1, max.0 - min.0, max.1 - min.1)
}

fn compile_mask(
    mask: &usvg::Mask,
    fontdb: &usvg::fontdb::Database,
    resources: &mut Resources<'_>,
) -> Arc<DrawingMask> {
    let key = std::ptr::from_ref(mask);
    if let Some(known) = resources.masks.get(&key) {
        return known.clone();
    }
    let area = mask.rect();
    let bounds = rect(area.x(), area.y(), area.width(), area.height());
    let mut surface = DrawSurface::new();
    if let Some(inner) = mask.mask() {
        let inner = compile_mask(inner, fontdb, resources);
        surface.begin_composite_group(1.0, bounds, BlendMode::Normal, Some(inner), false);
    }
    group(mask.root(), &mut surface, 1.0, fontdb, resources);
    if mask.mask().is_some() {
        surface.end_group();
    }
    let drawing = Arc::new(DrawingMask {
        bounds,
        luminance: mask.kind() == usvg::MaskType::Luminance,
        drawing: surface.finish(),
    });
    resources.masks.insert(key, drawing.clone());
    drawing
}

fn blend_mode(mode: usvg::BlendMode) -> Option<BlendMode> {
    use usvg::BlendMode as Svg;
    Some(match mode {
        Svg::Normal => BlendMode::Normal,
        Svg::Multiply => BlendMode::Multiply,
        Svg::Screen => BlendMode::Screen,
        Svg::Overlay => BlendMode::Overlay,
        Svg::Darken => BlendMode::Darken,
        Svg::Lighten => BlendMode::Lighten,
        Svg::ColorDodge => BlendMode::ColorDodge,
        Svg::ColorBurn => BlendMode::ColorBurn,
        Svg::HardLight => BlendMode::HardLight,
        Svg::SoftLight => BlendMode::SoftLight,
        Svg::Difference => BlendMode::Difference,
        Svg::Exclusion => BlendMode::Exclusion,
        Svg::Hue => BlendMode::Hue,
        Svg::Saturation => BlendMode::Saturation,
        Svg::Color => BlendMode::Color,
        Svg::Luminosity => BlendMode::Luminosity,
        Svg::PlusLighter => return None,
    })
}

/// A group can distribute its effects when its leaves are single solid strokes or fills
/// and their painted bounds, including antialiasing, do not overlap.
fn is_flat(group: &usvg::Group) -> bool {
    fn collect(group: &usvg::Group, boxes: &mut Vec<skia::Rect>) -> bool {
        for node in group.children() {
            match node {
                usvg::Node::Path(path) => {
                    if !path.is_visible() {
                        continue;
                    }
                    match (path.fill(), path.stroke()) {
                        (Some(fill), None) if solid_color(fill.paint()).is_some() => {}
                        (None, Some(stroke)) if solid_color(stroke.paint()).is_some() => {}
                        _ => return false,
                    }
                    let Some(bounds) = path.abs_stroke_bounding_box() else {
                        return false;
                    };
                    boxes.push(bounds);
                    if boxes.len() > 128 {
                        return false;
                    }
                }
                usvg::Node::Group(child)
                    if child.opacity().get() == 1.0
                        && child.mask().is_none()
                        && child.gouraud().is_none()
                        && child.blend_mode() == usvg::BlendMode::Normal =>
                {
                    if !collect(child, boxes) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }

    let mut boxes = Vec::new();
    collect(group, &mut boxes)
        && boxes.iter().enumerate().all(|(index, a)| {
            boxes[index + 1..].iter().all(|b| {
                const MARGIN: f32 = 0.5;
                a.right() + MARGIN <= b.left()
                    || b.right() + MARGIN <= a.left()
                    || a.bottom() + MARGIN <= b.top()
                    || b.bottom() + MARGIN <= a.top()
            })
        })
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect {
        x: PixelLength(x),
        y: PixelLength(y),
        width: PixelLength(width),
        height: PixelLength(height),
    }
}

fn add_image(image: &usvg::Image, items: &mut DrawSurface, resources: &mut Resources<'_>) {
    if !image.is_visible() {
        return;
    }
    let size = image.size();
    let bounds = rect(0.0, 0.0, size.width(), size.height());
    let data = match image.kind() {
        usvg::ImageKind::JPEG(data)
        | usvg::ImageKind::PNG(data)
        | usvg::ImageKind::GIF(data)
        | usvg::ImageKind::WEBP(data) => data,
        usvg::ImageKind::SVG(tree) => {
            items.save();
            items.clip_path(rect_path(bounds), false);
            group(tree.root(), items, 1.0, tree.fontdb(), resources);
            items.restore();
            return;
        }
    };
    let cached = resources
        .raster_images
        .entry(data.clone())
        .or_insert_with(
            || match crate::image::RasterImage::from_bytes(data.as_ref().clone()) {
                Ok(raster) => Some(Arc::new(crate::image::LoadedImage::Raster(raster))),
                Err(error) => {
                    log::warn!("SVG: cannot load an embedded image: {error}");
                    None
                }
            },
        );
    if let Some(image) = cached {
        items.image(bounds, image.clone());
    }
}

fn add_text(
    text: &usvg::Text,
    items: &mut DrawSurface,
    fontdb: &usvg::fontdb::Database,
    resources: &mut Resources<'_>,
) {
    let plain = text.layouted().iter().all(|span| {
        span.fill
            .as_ref()
            .is_none_or(|fill| solid_color(fill.paint()).is_some())
            && span.stroke.as_ref().is_none_or(|stroke| {
                solid_color(stroke.paint()).is_some()
                    && stroke.linejoin() != usvg::LineJoin::MiterClip
            })
    });
    if !plain {
        group(text.flattened(), items, 1.0, fontdb, resources);
    }
    let mut spans = Vec::new();
    for span in text.layouted() {
        let size = span.font_size.get();
        let mut glyphs = Vec::with_capacity(span.positioned_glyphs.len());
        for glyph in &span.positioned_glyphs {
            let key = (std::ptr::from_ref(fontdb), glyph.font);
            if let std::collections::hash_map::Entry::Vacant(slot) =
                resources.glyph_fonts.entry(key)
            {
                let font = fontdb
                    .with_face_data(glyph.font, |data, index| {
                        crate::layout::text::Font::load(Arc::new(data.to_vec()), index)
                    })
                    .flatten()
                    .and_then(|font| {
                        crate::layout::text::fallback::try_register_font(resources.fonts, font)
                    });
                let Some(font) = font else {
                    if plain {
                        group(text.flattened(), items, 1.0, fontdb, resources);
                    }
                    return;
                };
                slot.insert(font);
            }
            let font = resources.glyph_fonts[&key].clone();
            let id = crate::layout::text::font::GlyphIndex(glyph.id.0);
            if !plain && !font.is_color_glyph(id) {
                continue;
            }
            let scale = font.upem as f32 / size;
            glyphs.push(VectorGlyph {
                font,
                id,
                text: glyph.text.clone(),
                transform: transform(glyph.transform().pre_scale(scale, scale)),
            });
        }
        let fill = span
            .fill
            .as_ref()
            .and_then(|fill| Some((solid_color(fill.paint())?, fill.opacity().get())));
        let stroke = span.stroke.as_ref().and_then(|stroke| {
            Some((
                solid_color(stroke.paint())?,
                stroke.opacity().get(),
                stroke_style(stroke),
            ))
        });
        let fill = if plain {
            fill
        } else {
            Some(fill.unwrap_or((PaintColor::srgb(0, 0, 0, 255), 1.0)))
        };
        spans.push(VectorText {
            size: PixelLength(size),
            glyphs,
            fill,
            stroke,
            stroke_first: span.paint_order == usvg::PaintOrder::StrokeAndFill,
            color_glyphs_only: !plain,
        });
    }
    for (span, positioned) in text.layouted().iter().zip(spans) {
        if positioned.color_glyphs_only {
            if span.visible && !positioned.glyphs.is_empty() {
                items.vector_text(positioned);
            }
            continue;
        }
        for decoration in [&span.overline, &span.underline].into_iter().flatten() {
            add_path(decoration, items, 1.0, fontdb, resources);
        }
        if span.visible
            && !positioned.glyphs.is_empty()
            && (positioned.fill.is_some() || positioned.stroke.is_some())
        {
            items.vector_text(positioned);
        }
        if let Some(line) = &span.line_through {
            add_path(line, items, 1.0, fontdb, resources);
        }
    }
}

fn add_clip(clip: &usvg::ClipPath, items: &mut DrawSurface) {
    if let Some(outer) = clip.clip_path() {
        add_clip(outer, items);
    }
    // Use the same compound path and fill rule as the PDF clip painter.
    let mut paths = Vec::new();
    let mut rule = None;
    clip_shape(clip.root(), clip.transform(), &mut paths, &mut rule);
    if paths.is_empty() {
        paths = rect_path(Rect::default());
    }
    items.clip_path(paths, rule.unwrap_or(false));
}

fn clip_shape(
    group: &usvg::Group,
    t: Transform,
    paths: &mut Vec<PathSegment>,
    rule: &mut Option<bool>,
) {
    if group.clip_path().is_some() {
        log::warn!("SVG: a clip path inside of a clip path is not supported");
    }
    let t = t.pre_concat(group.transform());
    for node in group.children() {
        match node {
            usvg::Node::Path(path) if path.is_visible() => {
                rule.get_or_insert_with(|| {
                    path.fill()
                        .is_some_and(|fill| fill.rule() == usvg::FillRule::EvenOdd)
                });
                paths.extend(segments(path.data(), t));
            }
            usvg::Node::Group(group) => clip_shape(group, t, paths, rule),
            usvg::Node::Text(text) => clip_shape(text.flattened(), t, paths, rule),
            _ => {}
        }
    }
}

fn add_path(
    path: &usvg::Path,
    items: &mut DrawSurface,
    inherited_opacity: f32,
    fontdb: &usvg::fontdb::Database,
    resources: &mut Resources<'_>,
) {
    if !path.is_visible() {
        return;
    }
    let stroke_first = path.paint_order() == usvg::PaintOrder::StrokeAndFill;
    for stroke in if stroke_first {
        [true, false]
    } else {
        [false, true]
    } {
        if stroke {
            let Some(stroke) = path.stroke() else {
                continue;
            };
            let opacity = stroke.opacity().get() * inherited_opacity;
            if opacity == 0.0 {
                continue;
            }
            if let Some(color) = solid_color(stroke.paint())
                && stroke.linejoin() != usvg::LineJoin::MiterClip
            {
                items.path_paint(color, opacity, true);
                items.stroke_path(
                    segments(path.data(), Transform::identity()).collect(),
                    stroke_style(stroke),
                );
            } else {
                // Outlining lets the same fill geometry clip a gradient or a miter-clipped stroke.
                let mut style = stroke.to_tiny_skia();
                let dashed;
                let path = if let Some(dash) = style.dash.take() {
                    let Some(outline) = path.data().dash(&dash, 1.0) else {
                        continue;
                    };
                    dashed = outline;
                    &dashed
                } else {
                    path.data()
                };
                let Some(outline) = path.stroke(&style, 1.0) else {
                    continue;
                };
                paint_outline(
                    &outline,
                    false,
                    stroke.paint(),
                    opacity,
                    items,
                    fontdb,
                    resources,
                );
            }
        } else if let Some(fill) = path.fill()
            && !is_line(path.data())
        {
            paint_outline(
                path.data(),
                fill.rule() == usvg::FillRule::EvenOdd,
                fill.paint(),
                fill.opacity().get() * inherited_opacity,
                items,
                fontdb,
                resources,
            );
        }
    }
}

fn paint_outline(
    path: &skia::Path,
    even_odd: bool,
    paint: &usvg::Paint,
    opacity: f32,
    items: &mut DrawSurface,
    fontdb: &usvg::fontdb::Database,
    resources: &mut Resources<'_>,
) {
    if opacity == 0.0 {
        return;
    }
    let outline = segments(path, Transform::identity()).collect();
    if let Some(color) = solid_color(paint) {
        items.path_paint(color, opacity, false);
        items.fill_path(outline, even_odd);
    } else if let usvg::Paint::LinearGradient(gradient) = paint
        && gradient.x1() == gradient.x2()
        && gradient.y1() == gradient.y2()
    {
        if let Some(stop) = gradient.stops().last() {
            items.path_paint(
                crate::svg::paint_color(stop.color()),
                opacity * stop.opacity().get(),
                false,
            );
            items.fill_path(outline, even_odd);
        }
    } else if let usvg::Paint::Pattern(pattern) = paint {
        let area = pattern.rect();
        let matrix = pattern.transform().pre_translate(area.x(), area.y());
        let Some(bounds) = matrix
            .invert()
            .and_then(|inverse| path.bounds().transform(inverse))
        else {
            return;
        };
        let tile = compile_tile(pattern, fontdb, resources);
        items.save();
        items.clip_path(outline, even_odd);
        items.transform(transform(matrix));
        items.tile_pattern(
            tile,
            rect(bounds.x(), bounds.y(), bounds.width(), bounds.height()),
            opacity,
        );
        items.restore();
    } else {
        let bounds = path.bounds();
        let Some((gradient, matrix)) = resolve_gradient(paint, opacity, bounds) else {
            return;
        };
        items.save();
        items.clip_path(outline, even_odd);
        if !matrix.is_identity() {
            items.transform(transform(matrix));
        }
        items.gradient(gradient);
        items.restore();
    }
}

fn compile_tile(
    pattern: &usvg::Pattern,
    fontdb: &usvg::fontdb::Database,
    resources: &mut Resources<'_>,
) -> Arc<Subscene> {
    let key = std::ptr::from_ref(pattern);
    if let Some(tile) = resources.tiles.get(&key) {
        return tile.clone();
    }
    let area = pattern.rect();
    let mut surface = DrawSurface::new();
    group(pattern.root(), &mut surface, 1.0, fontdb, resources);
    let tile = Arc::new(Subscene {
        width: PixelLength(area.width()),
        height: PixelLength(area.height()),
        drawing: surface.finish(),
    });
    resources.tiles.insert(key, tile.clone());
    tile
}

fn resolve_gradient(
    paint: &usvg::Paint,
    opacity: f32,
    bounds: skia::Rect,
) -> Option<(Resolved, Transform)> {
    let (base, geometry): (&usvg::BaseGradient, _) = match paint {
        usvg::Paint::LinearGradient(g) => (
            &**g,
            Geometry::Linear {
                start: (g.x1(), g.y1()),
                end: (g.x2(), g.y2()),
            },
        ),
        usvg::Paint::RadialGradient(g) => (
            &**g,
            Geometry::FocalRadial {
                start: (g.fx(), g.fy()),
                start_radius: g.fr().get(),
                end: (g.cx(), g.cy()),
                end_radius: g.r().get(),
            },
        ),
        _ => return None,
    };
    let matrix = base.transform();
    // Work in the gradient's coordinate space so a gradient defined in a unit square stays reusable.
    let bounds = bounds.transform(matrix.invert()?)?;
    let stops: Vec<_> = base
        .stops()
        .iter()
        .map(|stop| {
            let mut color = crate::svg::paint_color(stop.color()).to_extended_srgb();
            color[3] = stop.opacity().get() * opacity;
            ResolvedStop {
                offset: stop.offset().get(),
                color,
            }
        })
        .collect();
    let (geometry, stops) = spread(geometry, stops, bounds, base.spread_method());
    let paint = BoxSize {
        x: bounds.x(),
        y: bounds.y(),
        width: bounds.width(),
        height: bounds.height(),
    };
    Some((
        Resolved {
            paint,
            geometry,
            stops,
            clip: false,
            tiling: None,
        },
        matrix,
    ))
}

fn spread(
    geometry: Geometry,
    stops: Vec<ResolvedStop>,
    bounds: skia::Rect,
    method: usvg::SpreadMethod,
) -> (Geometry, Vec<ResolvedStop>) {
    if method == usvg::SpreadMethod::Pad {
        return (geometry, stops);
    }
    let corners = [
        (bounds.left(), bounds.top()),
        (bounds.right(), bounds.top()),
        (bounds.left(), bounds.bottom()),
        (bounds.right(), bounds.bottom()),
    ];
    const MAX_PERIODS: i32 = 256;
    let (geometry, from, to) = match geometry {
        Geometry::Linear { start, end } => {
            let delta = (end.0 - start.0, end.1 - start.1);
            let length = delta.0 * delta.0 + delta.1 * delta.1;
            if length == 0.0 {
                return (geometry, stops);
            }
            let offsets =
                corners.map(|(x, y)| ((x - start.0) * delta.0 + (y - start.1) * delta.1) / length);
            let from = (offsets.into_iter().fold(0.0, f32::min).floor() as i32).max(-MAX_PERIODS);
            let to = (offsets.into_iter().fold(1.0, f32::max).ceil() as i32).min(MAX_PERIODS);
            let at = |t: i32| (start.0 + t as f32 * delta.0, start.1 + t as f32 * delta.1);
            (
                Geometry::Linear {
                    start: at(from),
                    end: at(to),
                },
                from,
                to,
            )
        }
        Geometry::FocalRadial {
            start,
            start_radius,
            end,
            end_radius,
        } if start == end && end_radius > start_radius => {
            let far = corners
                .into_iter()
                .map(|(x, y)| (x - end.0).hypot(y - end.1))
                .fold(0.0, f32::max);
            let delta = end_radius - start_radius;
            let to = (((far - start_radius) / delta).ceil() as i32).clamp(1, MAX_PERIODS);
            (
                Geometry::FocalRadial {
                    start,
                    start_radius,
                    end,
                    end_radius: start_radius + to as f32 * delta,
                },
                0,
                to,
            )
        }
        _ => {
            log::warn!(
                "SVG: the spread method of a radial gradient with a focal point is not supported"
            );
            return (geometry, stops);
        }
    };
    let periods = (to - from) as f32;
    let mut expanded = Vec::with_capacity((to - from) as usize * stops.len());
    for period in from..to {
        let reflect = method == usvg::SpreadMethod::Reflect && period.rem_euclid(2) == 1;
        let offset = (period - from) as f32;
        let normalize = |t: f32| (offset + t) / periods;
        if reflect {
            expanded.extend(stops.iter().rev().map(|stop| ResolvedStop {
                offset: normalize(1.0 - stop.offset),
                ..*stop
            }));
        } else {
            expanded.extend(stops.iter().map(|stop| ResolvedStop {
                offset: normalize(stop.offset),
                ..*stop
            }));
        }
    }
    (geometry, expanded)
}

pub(crate) fn stroke_style(stroke: &usvg::Stroke) -> PathStroke {
    PathStroke {
        width: PixelLength(stroke.width().get()),
        cap: stroke.linecap(),
        join: stroke.linejoin(),
        miter_limit: stroke.miterlimit().get(),
        dashes: stroke.dasharray().unwrap_or_default().into(),
        dash_offset: stroke.dashoffset(),
    }
}

fn solid_color(paint: &usvg::Paint) -> Option<PaintColor> {
    match paint {
        usvg::Paint::Color(color) => Some(crate::svg::paint_color(*color)),
        _ => None,
    }
}

/// Converts quadratic curves to cubics while preserving the current point of each subpath.
pub(crate) fn segments(path: &skia::Path, t: Transform) -> impl Iterator<Item = PathSegment> + '_ {
    let map = move |p: skia::Point| {
        Point::new(
            PixelLength(t.sx * p.x + t.kx * p.y + t.tx),
            PixelLength(t.ky * p.x + t.sy * p.y + t.ty),
        )
    };
    let mut current = skia::Point::zero();
    let mut start = current;
    path.segments().map(move |segment| match segment {
        skia::PathSegment::MoveTo(p) => {
            current = p;
            start = p;
            PathSegment::MoveTo(map(p))
        }
        skia::PathSegment::LineTo(p) => {
            current = p;
            PathSegment::LineTo(map(p))
        }
        skia::PathSegment::QuadTo(q, p) => {
            let control = |from: skia::Point| {
                skia::Point::from_xy(
                    from.x + (q.x - from.x) * 2.0 / 3.0,
                    from.y + (q.y - from.y) * 2.0 / 3.0,
                )
            };
            let a = control(current);
            let b = control(p);
            current = p;
            PathSegment::CurveTo(map(a), map(b), map(p))
        }
        skia::PathSegment::CubicTo(a, b, p) => {
            current = p;
            PathSegment::CurveTo(map(a), map(b), map(p))
        }
        skia::PathSegment::Close => {
            current = start;
            PathSegment::Close
        }
    })
}

/// Some PDF viewers paint a hairline for a fill of a path that lies on one line.
pub(crate) fn is_line(path: &skia::Path) -> bool {
    let mut points = path.points().iter().copied();
    let Some(first) = points.next() else {
        return true;
    };
    if path.segments().any(|segment| {
        matches!(
            segment,
            skia::PathSegment::QuadTo(..) | skia::PathSegment::CubicTo(..)
        )
    }) {
        return false;
    }
    let Some(second) = points.clone().find(|p| *p != first) else {
        return true;
    };
    let (dx, dy) = (second.x - first.x, second.y - first.y);
    let length_squared = dx * dx + dy * dy;
    points.all(|p| {
        let cross = dx * (p.y - first.y) - dy * (p.x - first.x);
        cross * cross <= 1e-10 * length_squared * length_squared
    })
}
