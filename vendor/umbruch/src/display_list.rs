pub(crate) mod svg_paths;
pub mod text;

use crate::layout::components::ImageBox;
use crate::layout::components::{
    Decoration, DecorationFragment, EdgeValues, GraphicsOp, Hyperlink, Hyperlinks, Paragraph,
    Position, TextOperator, TransformMatrix, VectorGraphics,
};
use crate::layout::normal_formatting::Pages;
use crate::layout::paint_events::{PagePlan, PaintEntry, PaintKind};
use crate::style::properties::background::{image_tiles, resolve_layer};
use crate::style::properties::computed::{
    ComputedValues, LengthPercentage, PaintColor, PixelLength,
};
use crate::style::properties::gradient::{
    BoxSize, Image, Position as BackgroundPosition, Resolved,
};
use crate::style::properties::specified::BackgroundBox;
use crate::style::properties::specified::ObjectFit;
use crate::style::properties::specified::{BlendMode, BorderStyle};

use specs::prelude::*;
use std::ops::Deref;

#[derive(Debug, Copy, Clone, Default, PartialEq)]
pub struct Point {
    pub x: PixelLength,
    pub y: PixelLength,
}

#[derive(Debug, Copy, Clone, Default, PartialEq)]
pub struct Rect {
    pub x: PixelLength,
    pub y: PixelLength,
    pub width: PixelLength,
    pub height: PixelLength,
}

impl Rect {
    pub fn xmax(self) -> PixelLength {
        self.x + self.width
    }

    pub fn ymax(self) -> PixelLength {
        self.y + self.height
    }

    fn contains_rect(self, other: Rect) -> bool {
        let edge = |origin: PixelLength, length: PixelLength| {
            i64::from(origin.to_subpixels()) + i64::from(length.to_subpixels())
        };
        self.x <= other.x
            && self.y <= other.y
            && edge(other.x, other.width) <= edge(self.x, self.width)
            && edge(other.y, other.height) <= edge(self.y, self.height)
    }

    /// Create a rect exactly large enough to encompass `self` and `other`.
    pub fn union(self, other: Rect) -> Rect {
        let xmin = if self.x <= other.x { self.x } else { other.x };
        let ymin = if self.y <= other.y { self.y } else { other.y };
        let xmax = if self.xmax() >= other.xmax() {
            self.xmax()
        } else {
            other.xmax()
        };
        let ymax = if self.ymax() >= other.ymax() {
            self.ymax()
        } else {
            other.ymax()
        };
        Rect {
            x: xmin,
            y: ymin,
            width: xmax - xmin,
            height: ymax - ymin,
        }
    }
}

impl Point {
    pub fn new(x: PixelLength, y: PixelLength) -> Self {
        Point { x, y }
    }
}

/// One element of a path, in layout coordinates.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum PathSegment {
    MoveTo(Point),
    LineTo(Point),
    CurveTo(Point, Point, Point),
    Close,
}

/// Fraction of the radius at which the control points of a Bézier curve approximating a quarter
/// ellipse are placed.
const KAPPA: f32 = 0.552_284_75;

/// A closed path that follows `rect` with elliptical corners of radius `(rx, ry)` in the order
/// top-left, top-right, bottom-right, bottom-left. The radii must already fit into `rect`.
pub fn rounded_rect_path(rect: Rect, radii: [(PixelLength, PixelLength); 4]) -> Vec<PathSegment> {
    let p = |x: PixelLength, y: PixelLength| Point::new(x, y);
    let [tl, tr, br, bl] = radii;
    let (x0, y0, x1, y1) = (rect.x, rect.y, rect.xmax(), rect.ymax());
    let mut path = vec![
        PathSegment::MoveTo(p(x0 + tl.0, y0)),
        PathSegment::LineTo(p(x1 - tr.0, y0)),
    ];
    // each corner is a curve from the end of one side to the start of the next
    path.push(PathSegment::CurveTo(
        p(x1 - tr.0 + tr.0 * KAPPA, y0),
        p(x1, y0 + tr.1 - tr.1 * KAPPA),
        p(x1, y0 + tr.1),
    ));
    path.push(PathSegment::LineTo(p(x1, y1 - br.1)));
    path.push(PathSegment::CurveTo(
        p(x1, y1 - br.1 + br.1 * KAPPA),
        p(x1 - br.0 + br.0 * KAPPA, y1),
        p(x1 - br.0, y1),
    ));
    path.push(PathSegment::LineTo(p(x0 + bl.0, y1)));
    path.push(PathSegment::CurveTo(
        p(x0 + bl.0 - bl.0 * KAPPA, y1),
        p(x0, y1 - bl.1 + bl.1 * KAPPA),
        p(x0, y1 - bl.1),
    ));
    path.push(PathSegment::LineTo(p(x0, y0 + tl.1)));
    path.push(PathSegment::CurveTo(
        p(x0, y0 + tl.1 - tl.1 * KAPPA),
        p(x0 + tl.0 - tl.0 * KAPPA, y0),
        p(x0 + tl.0, y0),
    ));
    path.push(PathSegment::Close);
    path
}

/// A side of a box, for the borders: where the outside is, and which tones of the colour the
/// styles `inset`, `outset`, `groove` and `ridge` use (they are lit from the top left).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

impl Side {
    /// The direction away from the box, in page coordinates (y grows downwards).
    fn outward(self) -> (f32, f32) {
        match self {
            Side::Top => (0.0, -1.0),
            Side::Right => (1.0, 0.0),
            Side::Bottom => (0.0, 1.0),
            Side::Left => (-1.0, 0.0),
        }
    }

    fn is_top_left(self) -> bool {
        matches!(self, Side::Top | Side::Left)
    }
}

/// The two tones that the borders `inset`, `outset`, `groove` and `ridge` have: the light one
/// and the dark one. A colour that is light enough is the light tone and the dark one is derived
/// from it; for a dark colour it is the other way round, so that the tones still differ.
fn border_tones(color: PaintColor) -> (PaintColor, PaintColor) {
    // the other tone is worked out in sRGB (from the colour clipped to it, if it is outside of
    // the gamut), and the colour itself is kept as it is for the tone that it is
    let srgb = color.clip_to_srgb();
    let value = srgb.red.max(srgb.green).max(srgb.blue) as f32 / 255.0;
    let scale =
        |channel: u8, factor: f32| (channel as f32 * factor).round().clamp(0.0, 255.0) as u8;
    let brighten = |channel: u8| (channel as f32 + (255.0 - channel as f32) * 0.4).round() as u8;
    if value >= 0.5 {
        // the dark tone takes a third of the value off, like the borders of the browsers do
        let factor = ((value - 0.33) / value).max(0.0);
        let dark = PaintColor::srgb(
            scale(srgb.red, factor),
            scale(srgb.green, factor),
            scale(srgb.blue, factor),
            srgb.alpha,
        );
        (color, dark)
    } else {
        let light = PaintColor::srgb(
            brighten(srgb.red),
            brighten(srgb.green),
            brighten(srgb.blue),
            srgb.alpha,
        );
        (light, color)
    }
}

/// The colour that a side of a border with `style` is painted in, if it has only one: `inset`
/// and `outset` borders are light on two sides and dark on the other two.
fn single_tone(style: BorderStyle, side: Side, color: PaintColor) -> PaintColor {
    let (light, dark) = border_tones(color);
    match style {
        BorderStyle::Inset => {
            if side.is_top_left() {
                dark
            } else {
                light
            }
        }
        BorderStyle::Outset => {
            if side.is_top_left() {
                light
            } else {
                dark
            }
        }
        _ => color,
    }
}

/// A rectangle as a path.
fn rect_subpath(x0: f32, y0: f32, x1: f32, y1: f32, path: &mut Vec<PathSegment>) {
    let p = |x: f32, y: f32| Point::new(PixelLength(x), PixelLength(y));
    path.push(PathSegment::MoveTo(p(x0, y0)));
    path.push(PathSegment::LineTo(p(x1, y0)));
    path.push(PathSegment::LineTo(p(x1, y1)));
    path.push(PathSegment::LineTo(p(x0, y1)));
    path.push(PathSegment::Close);
}

/// A circle as a path.
fn circle_subpath(cx: f32, cy: f32, radius: f32, path: &mut Vec<PathSegment>) {
    let p = |x: f32, y: f32| Point::new(PixelLength(x), PixelLength(y));
    let k = radius * KAPPA;
    path.push(PathSegment::MoveTo(p(cx + radius, cy)));
    path.push(PathSegment::CurveTo(
        p(cx + radius, cy + k),
        p(cx + k, cy + radius),
        p(cx, cy + radius),
    ));
    path.push(PathSegment::CurveTo(
        p(cx - k, cy + radius),
        p(cx - radius, cy + k),
        p(cx - radius, cy),
    ));
    path.push(PathSegment::CurveTo(
        p(cx - radius, cy - k),
        p(cx - k, cy - radius),
        p(cx, cy - radius),
    ));
    path.push(PathSegment::CurveTo(
        p(cx + k, cy - radius),
        p(cx + radius, cy - k),
        p(cx + radius, cy),
    ));
    path.push(PathSegment::Close);
}

/// The dashes of a border from `a` to `b`, which are on an axis, as a path of rectangles of the
/// given thickness, centered on the line. The dashes and the gaps between them are as long as
/// the length of the line allows, with a dash at both ends.
fn dashes_path(a: (f32, f32), b: (f32, f32), thickness: f32) -> Vec<PathSegment> {
    let length = (b.0 - a.0).abs() + (b.1 - a.1).abs();
    let dash = if thickness < 3.0 {
        3.0 * thickness
    } else {
        2.0 * thickness
    };
    let wanted_gap = dash;
    let count = (((length + wanted_gap) / (dash + wanted_gap)).round() as usize).max(1);
    let (dash, gap) = if count == 1 {
        (length, 0.0)
    } else {
        (
            dash,
            ((length - count as f32 * dash) / (count - 1) as f32).max(0.0),
        )
    };
    let horizontal = a.1 == b.1;
    let (min_x, min_y) = (a.0.min(b.0), a.1.min(b.1));
    let half = thickness / 2.0;
    let mut path = vec![];
    for i in 0..count {
        let from = i as f32 * (dash + gap);
        let to = from + dash;
        if horizontal {
            rect_subpath(
                min_x + from,
                min_y - half,
                min_x + to,
                min_y + half,
                &mut path,
            );
        } else {
            rect_subpath(
                min_x - half,
                min_y + from,
                min_x + half,
                min_y + to,
                &mut path,
            );
        }
    }
    path
}

/// The dots of a border from `a` to `b`, which are on an axis: circles as wide as the border
/// that touch their neighbours' gaps of the same width.
fn dots_path(a: (f32, f32), b: (f32, f32), thickness: f32) -> Vec<PathSegment> {
    let length = (b.0 - a.0).abs() + (b.1 - a.1).abs();
    let count = ((length / (2.0 * thickness)).round() as usize).max(1);
    let pitch = length / count as f32;
    let horizontal = a.1 == b.1;
    let (min_x, min_y) = (a.0.min(b.0), a.1.min(b.1));
    let mut path = vec![];
    for i in 0..count {
        let along = (i as f32 + 0.5) * pitch;
        let (cx, cy) = if horizontal {
            (min_x + along, min_y)
        } else {
            (min_x, min_y + along)
        };
        circle_subpath(cx, cy, thickness / 2.0, &mut path);
    }
    path
}

/// Resolves the radii of the corners of a border box and scales them down so that they do not
/// overlap, as specified in https://www.w3.org/TR/css-backgrounds-3/#corner-overlap
fn resolve_radii(
    radius: &crate::layout::components::CornerRadii,
    width: PixelLength,
    height: PixelLength,
) -> [(PixelLength, PixelLength); 4] {
    use crate::style::properties::computed::LengthPercentage as Lp;
    let resolve = |lp: Lp, container: PixelLength| lp.absolute(container);
    let resolve_corner = |lp: Lp| {
        let rx = resolve(lp, width);
        let ry = resolve(lp, height);
        (
            if rx.to_px() > 0.0 {
                rx
            } else {
                PixelLength(0.0)
            },
            if ry.to_px() > 0.0 {
                ry
            } else {
                PixelLength(0.0)
            },
        )
    };
    let mut r = [
        resolve_corner(radius.top_left),
        resolve_corner(radius.top_right),
        resolve_corner(radius.bottom_right),
        resolve_corner(radius.bottom_left),
    ];
    let mut factor = 1.0f32;
    let mut limit = |available: PixelLength, sum: PixelLength| {
        if sum.to_px() > 0.0 {
            factor = factor.min(available.to_px() / sum.to_px());
        }
    };
    limit(width, r[0].0 + r[1].0);
    limit(width, r[3].0 + r[2].0);
    limit(height, r[0].1 + r[3].1);
    limit(height, r[1].1 + r[2].1);
    if factor < 1.0 {
        let factor = factor.max(0.0);
        for (rx, ry) in &mut r {
            *rx = *rx * factor;
            *ry = *ry * factor;
        }
    }
    r
}

/// A closed path around `rect`.
/// The complementary error function (Abramowitz and Stegun 7.1.26, an error below 1.5e-7).
fn erfc(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_74 + t * (1.421_413_8 + t * (-1.453_152_1 + t * 1.061_405_4))));
    let erf = 1.0 - poly * (-x * x).exp();
    if x >= 0.0 { 1.0 - erf } else { 1.0 + erf }
}

/// Radii that fit into a box of the size `width` by `height`: all are scaled down by the same
/// factor if two of them would meet on a side that is too short.
fn fit_radii(
    radii: [(PixelLength, PixelLength); 4],
    width: PixelLength,
    height: PixelLength,
) -> [(PixelLength, PixelLength); 4] {
    let [tl, tr, br, bl] = radii;
    let mut factor = 1.0_f32;
    for (sum, size) in [
        (tl.0.to_px() + tr.0.to_px(), width.to_px()),
        (bl.0.to_px() + br.0.to_px(), width.to_px()),
        (tl.1.to_px() + bl.1.to_px(), height.to_px()),
        (tr.1.to_px() + br.1.to_px(), height.to_px()),
    ] {
        if sum > size && sum > 0.0 {
            factor = factor.min(size / sum);
        }
    }
    radii.map(|(rx, ry)| {
        (
            PixelLength(rx.to_px() * factor),
            PixelLength(ry.to_px() * factor),
        )
    })
}

fn rect_path(rect: Rect) -> Vec<PathSegment> {
    let p = |x: PixelLength, y: PixelLength| Point::new(x, y);
    vec![
        PathSegment::MoveTo(p(rect.x, rect.y)),
        PathSegment::LineTo(p(rect.xmax(), rect.y)),
        PathSegment::LineTo(p(rect.xmax(), rect.ymax())),
        PathSegment::LineTo(p(rect.x, rect.ymax())),
        PathSegment::Close,
    ]
}

fn cycle<T: Clone>(values: &[T], index: usize, default: T) -> T {
    if values.is_empty() {
        default
    } else {
        values[index % values.len()].clone()
    }
}

/// The gradients in the `background-image` of a style, in the order they are painted (the
/// first image is on top, so it is painted last). `area` is the padding box, `paint` the border
/// box and `content` the content box: the boxes that `background-origin` positions and sizes the
/// images in and `background-clip` clips them to.
fn background_gradients(
    style: &ComputedValues,
    area: Rect,
    paint: Rect,
    content: Rect,
) -> Vec<Layer> {
    use crate::style::properties::color::color_to_paint;
    use crate::style::properties::specified::BackgroundBox;
    let current = color_to_paint(style.appearance.color);
    let size = |rect: Rect| BoxSize {
        x: rect.x.to_px(),
        y: rect.y.to_px(),
        width: rect.width.to_px(),
        height: rect.height.to_px(),
    };
    let clips = &style.background.background_clip;
    let (area_rect, paint_rect) = (area, paint);
    let origins = &style.background.background_origin;
    // the box that the image of a layer is positioned in
    let origin_of = |index: usize| match cycle(origins, index, BackgroundBox::PaddingBox) {
        BackgroundBox::BorderBox => size(paint_rect),
        BackgroundBox::PaddingBox => size(area_rect),
        BackgroundBox::ContentBox => size(content),
    };
    let modes = &style.background.background_blend_mode;
    style
        .background
        .background_image
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(index, image)| match image {
            Image::Gradient(gradient) => {
                let background = &style.background;
                let clip = match cycle(clips, index, BackgroundBox::BorderBox) {
                    BackgroundBox::BorderBox => paint_rect,
                    BackgroundBox::PaddingBox => area_rect,
                    BackgroundBox::ContentBox => content,
                };
                let gradient = resolve_layer(
                    &gradient.with_current_color(current),
                    &cycle(&background.background_size, index, Default::default()),
                    &cycle(
                        &background.background_position,
                        index,
                        BackgroundPosition {
                            x: Default::default(),
                            y: Default::default(),
                        },
                    ),
                    cycle(&background.background_repeat, index, Default::default()),
                    origin_of(index),
                    size(clip),
                )?;
                let blend = if modes.is_empty() {
                    BlendMode::Normal
                } else {
                    modes[index % modes.len()]
                };
                Some(Layer::Gradient(GradientLayer {
                    gradient,
                    blend,
                    clip,
                }))
            }
            Image::Url(url) => {
                let image = url.load()?;
                let background = &style.background;
                let clip = match cycle(clips, index, BackgroundBox::BorderBox) {
                    BackgroundBox::BorderBox => paint_rect,
                    BackgroundBox::PaddingBox => area_rect,
                    BackgroundBox::ContentBox => content,
                };
                let tiles = image_tiles(
                    image.size(),
                    &cycle(&background.background_size, index, Default::default()),
                    &cycle(
                        &background.background_position,
                        index,
                        BackgroundPosition {
                            x: Default::default(),
                            y: Default::default(),
                        },
                    ),
                    cycle(&background.background_repeat, index, Default::default()),
                    origin_of(index),
                    size(clip),
                );
                if tiles.is_empty() {
                    return None;
                }
                let rect = |tile: BoxSize| Rect {
                    x: PixelLength(tile.x),
                    y: PixelLength(tile.y),
                    width: PixelLength(tile.width),
                    height: PixelLength(tile.height),
                };
                Some(Layer::Image {
                    image: image.clone(),
                    tiles: tiles.into_iter().map(rect).collect(),
                    clip,
                })
            }
            Image::None => None,
        })
        .collect()
}

/// A gradient of a background with the way it is blended with the layers below.
#[derive(Debug, Clone)]
pub struct GradientLayer {
    pub gradient: Resolved,
    pub blend: BlendMode,
    /// The box that the layer is clipped to (`background-clip`).
    pub clip: Rect,
}

/// A layer of a background.
#[derive(Debug, Clone)]
pub enum Layer {
    Gradient(GradientLayer),
    /// An image, drawn once in every tile.
    Image {
        image: std::sync::Arc<crate::image::LoadedImage>,
        tiles: Vec<Rect>,
        /// The box that the layer is clipped to (`background-clip`).
        clip: Rect,
    },
}

impl Layer {
    /// How the layer is blended with the ones below. An image is not blended.
    fn blend(&self) -> BlendMode {
        match self {
            Layer::Gradient(layer) => layer.blend,
            Layer::Image { .. } => BlendMode::Normal,
        }
    }
}

/// A background whose layers are blended. The layers only blend with each other, so they are
/// painted as one isolated group.
#[derive(Debug, Clone)]
pub struct BlendGroup {
    /// The (rounded) border box.
    pub clip: Vec<PathSegment>,
    pub bbox: Rect,
    pub color: PaintColor,
    /// From bottom to top.
    pub layers: Vec<GradientLayer>,
}

#[derive(Debug, Clone)]
pub struct ColorGlyphItem {
    pub origin: Point,
    pub size: PixelLength,
    pub font: crate::layout::text::font::FontName,
    pub glyph: crate::layout::text::font::GlyphIndex,
    pub color: PaintColor,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathStroke {
    pub width: PixelLength,
    pub cap: usvg::LineCap,
    pub join: usvg::LineJoin,
    pub miter_limit: f32,
    pub dashes: std::sync::Arc<[f32]>,
    pub dash_offset: f32,
}

/// A positioned glyph in a vector text span. Its transform places a glyph sized in CSS pixels.
#[derive(Debug, Clone)]
pub struct VectorGlyph {
    pub font: std::sync::Arc<crate::layout::text::Font>,
    pub id: crate::layout::text::font::GlyphIndex,
    pub text: String,
    pub transform: [f32; 6],
}

#[derive(Debug, Clone)]
pub struct VectorText {
    pub size: PixelLength,
    pub glyphs: Vec<VectorGlyph>,
    pub fill: Option<(PaintColor, f32)>,
    pub stroke: Option<(PaintColor, f32, PathStroke)>,
    pub stroke_first: bool,
    pub color_glyphs_only: bool,
}

/// An alpha or luminance mask in the drawing's local coordinates.
#[derive(Debug)]
pub struct DrawingMask {
    pub bounds: Rect,
    pub luminance: bool,
    pub drawing: Drawing,
}

/// A reusable drawing in local CSS-pixel coordinates, clipped to its viewport.
#[derive(Debug)]
pub struct Subscene {
    pub width: PixelLength,
    pub height: PixelLength,
    pub drawing: Drawing,
}

#[derive(Debug, Clone)]
pub enum DisplayItem {
    LineString {
        points: Vec<Point>,
        line_width: PixelLength,
    },
    FilledRect(Rect),
    /// Fills a closed path with the current fill colour.
    FillPath {
        path: Vec<PathSegment>,
        even_odd: bool,
    },
    /// Strokes a path with the current stroke color.
    StrokePath {
        path: Vec<PathSegment>,
        style: PathStroke,
    },
    /// Intersects the clip with the path, until the enclosing `Pop`.
    ClipPath {
        path: Vec<PathSegment>,
        even_odd: bool,
    },
    /// Paints a gradient over the current clip.
    Gradient(Box<Resolved>),
    /// Repeat a reusable scene over a bounded area in the current drawing coordinates.
    TilePattern {
        tile: std::sync::Arc<Subscene>,
        bounds: Rect,
        opacity: f32,
    },
    /// Paints background layers that have a blend mode.
    BlendGroup(Box<BlendGroup>),
    /// Paints an image into a rectangle.
    Image {
        rect: Rect,
        image: std::sync::Arc<crate::image::LoadedImage>,
    },
    /// Paints a drawing with a local-to-page transform and a clip in page coordinates.
    DrawSubscene {
        scene: std::sync::Arc<Subscene>,
        transform: [f32; 6],
        clip: Rect,
    },
    Color(PaintColor),
    StrokeColor(PaintColor),
    PathPaint {
        color: PaintColor,
        opacity: f32,
        stroke: bool,
    },
    /// A colour glyph (an emoji) painted from the `COLR` table of its font, whose origin is on
    /// the baseline at the point.
    ColorGlyph(Box<ColorGlyphItem>),
    Paragraph(Paragraph),
    VectorText(Box<VectorText>),
    GouraudMesh(std::sync::Arc<usvg::GouraudMesh>),
    Translate(PixelLength, PixelLength),
    /// Applies a transformation (the CSS `transform`) to what follows, until the enclosing `Pop`.
    /// The matrix is in the coordinates of the page: pixels, y pointing down.
    Transform([f32; 6]),
    /// Paints the items up to the matching `EndGroup` as a group that is made translucent as a
    /// whole (the CSS `opacity`). `bbox` covers everything that the group paints.
    BeginGroup {
        opacity: f32,
        bbox: Rect,
        blend: BlendMode,
        mask: Option<std::sync::Arc<DrawingMask>>,
        /// Each child can be composited independently without changing the result.
        flat: bool,
    },
    EndGroup,
    Push,
    Pop,
}

/// A finished sequence in painting order, shared by pages and reusable subscenes.
#[derive(Debug, Clone, Default)]
pub struct Drawing {
    items: std::sync::Arc<[DisplayItem]>,
}

impl Drawing {
    pub fn items(&self) -> impl ExactSizeIterator<Item = &DisplayItem> {
        self.items.iter()
    }

    fn prepare_images(
        &mut self,
        islands: &[Option<std::sync::Arc<Subscene>>],
        fonts: &mut crate::layout::FontMap,
        raster_images: &mut svg_paths::RasterImages,
    ) {
        for item in std::sync::Arc::make_mut(&mut self.items) {
            let DisplayItem::Image { rect, image } = item else {
                continue;
            };
            let crate::image::LoadedImage::Svg(svg) = &**image else {
                continue;
            };
            let scene = svg.prepare_subscene(islands, fonts, raster_images);
            let (scale, origin) = svg.placement(*rect);
            *item = DisplayItem::DrawSubscene {
                scene,
                transform: [scale, 0.0, 0.0, scale, origin.x.to_px(), origin.y.to_px()],
                clip: *rect,
            };
        }
    }
}

/// Records an ordered sequence of drawing operations in CSS-pixel coordinates.
/// Graphics state, including transforms and clips, is scoped by save/restore.
#[derive(Debug, Default)]
pub struct DrawSurface {
    items: Vec<DisplayItem>,
}

impl DrawSurface {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn save(&mut self) {
        self.items.push(DisplayItem::Push);
    }
    pub fn restore(&mut self) {
        self.items.push(DisplayItem::Pop);
    }
    /// Concatenate a transform in CSS pixels, with the y axis pointing down.
    pub fn transform(&mut self, matrix: [f32; 6]) {
        self.items.push(DisplayItem::Transform(matrix));
    }
    pub fn translate(&mut self, x: PixelLength, y: PixelLength) {
        self.items.push(DisplayItem::Translate(x, y));
    }
    /// Begin an isolated opacity group; finish it with `end_group`.
    pub fn begin_group(&mut self, opacity: f32, bbox: Rect) {
        self.begin_blended_group(opacity, bbox, BlendMode::Normal);
    }
    pub fn begin_blended_group(&mut self, opacity: f32, bbox: Rect, blend: BlendMode) {
        self.begin_composite_group(opacity, bbox, blend, None, false);
    }
    pub(crate) fn begin_composite_group(
        &mut self,
        opacity: f32,
        bbox: Rect,
        blend: BlendMode,
        mask: Option<std::sync::Arc<DrawingMask>>,
        flat: bool,
    ) {
        self.items.push(DisplayItem::BeginGroup {
            opacity,
            bbox,
            blend,
            mask,
            flat,
        });
    }
    pub fn end_group(&mut self) {
        self.items.push(DisplayItem::EndGroup);
    }
    pub fn fill_color(&mut self, color: PaintColor) {
        self.items.push(DisplayItem::Color(color));
    }
    pub fn stroke_color(&mut self, color: PaintColor) {
        self.items.push(DisplayItem::StrokeColor(color));
    }
    pub fn gouraud_mesh(&mut self, mesh: std::sync::Arc<usvg::GouraudMesh>) {
        self.items.push(DisplayItem::GouraudMesh(mesh));
    }
    pub fn vector_text(&mut self, span: VectorText) {
        self.items.push(DisplayItem::VectorText(Box::new(span)));
    }
    pub fn path_paint(&mut self, color: PaintColor, opacity: f32, stroke: bool) {
        self.items.push(DisplayItem::PathPaint {
            color,
            opacity,
            stroke,
        });
    }
    pub fn fill_rect(&mut self, rect: Rect) {
        self.items.push(DisplayItem::FilledRect(rect));
    }
    pub fn fill_path(&mut self, path: Vec<PathSegment>, even_odd: bool) {
        self.items.push(DisplayItem::FillPath { path, even_odd });
    }
    pub fn stroke_path(&mut self, path: Vec<PathSegment>, style: PathStroke) {
        self.items.push(DisplayItem::StrokePath { path, style });
    }
    pub fn clip_path(&mut self, path: Vec<PathSegment>, even_odd: bool) {
        self.items.push(DisplayItem::ClipPath { path, even_odd });
    }
    pub fn image(&mut self, rect: Rect, image: std::sync::Arc<crate::image::LoadedImage>) {
        self.items.push(DisplayItem::Image { rect, image });
    }
    /// Draw a reusable scene, clipped in the caller's coordinate space.
    pub fn draw_subscene(
        &mut self,
        scene: std::sync::Arc<Subscene>,
        transform: [f32; 6],
        clip: Rect,
    ) {
        self.items.push(DisplayItem::DrawSubscene {
            scene,
            transform,
            clip,
        });
    }
    pub fn tile_pattern(&mut self, tile: std::sync::Arc<Subscene>, bounds: Rect, opacity: f32) {
        self.items.push(DisplayItem::TilePattern {
            tile,
            bounds,
            opacity,
        });
    }
    pub fn blend_group(&mut self, group: BlendGroup) {
        self.items.push(DisplayItem::BlendGroup(Box::new(group)));
    }
    pub fn gradient(&mut self, gradient: Resolved) {
        self.items.push(DisplayItem::Gradient(Box::new(gradient)));
    }
    pub fn line_string(&mut self, points: Vec<Point>, line_width: PixelLength) {
        self.items
            .push(DisplayItem::LineString { points, line_width });
    }
    pub fn finish(self) -> Drawing {
        Drawing {
            items: self.items.into(),
        }
    }
}

#[derive(Debug, Clone)]
struct DisplayElement {
    entity: Entity,
    item: DisplayItem,
}

type PaintKey = (PaintKind, Entity);

/// The order and the scope of what a page paints, from the page plan (the CSS painting order).
struct PlannedOrder(std::collections::HashMap<PaintKey, (usize, Option<Entity>)>);

impl PlannedOrder {
    fn new(plan: &PagePlan) -> Self {
        let mut entries = std::collections::HashMap::new();
        let mut scopes = Vec::new();
        for (rank, entry) in plan.entries.iter().enumerate() {
            let key = match *entry {
                PaintEntry::Decoration { entity, .. } => (PaintKind::Decoration, entity),
                PaintEntry::CollapsedBorders(entity) => (PaintKind::CollapsedBorders, entity),
                PaintEntry::Image(entity) => (PaintKind::Image, entity),
                PaintEntry::Paragraph(entity) => (PaintKind::Paragraph, entity),
                PaintEntry::VectorGraphics(entity) => (PaintKind::VectorGraphics, entity),
                PaintEntry::PageBackground | PaintEntry::CanvasBackground => continue,
                PaintEntry::BeginScope(owner) => {
                    scopes.push(owner);
                    continue;
                }
                PaintEntry::EndScope(owner) => {
                    let closed = scopes.pop();
                    debug_assert_eq!(closed, Some(owner), "the scopes of a plan are nested");
                    continue;
                }
            };
            // (what is in the plan twice is painted where it is first)
            entries.entry(key).or_insert((rank, scopes.last().copied()));
        }
        Self(entries)
    }
}

struct RankedCommand {
    rank: i64,
    scope: Option<Entity>,
    /// The box that the scope is of paints this itself (its background and border): inside of its
    /// transform and opacity, but not cut off by its own `overflow`.
    own: bool,
    item: Option<DisplayItem>,
}

enum PaintNode {
    Commands(std::ops::Range<usize>),
    /// A scope. The outer part of the scope of a box has its transform and opacity, and holds its
    /// own decoration and the inner part; the inner part, if the box has an `overflow` that clips,
    /// has the clip and holds everything inside of the box.
    Scope {
        owner: Entity,
        index: usize,
        inner: bool,
    },
}

/// Both ordering policies feed the same scope tree and lower through the same surface.
#[derive(Default)]
struct OrderedPaint {
    nodes: Vec<(usize, PaintNode)>,
    scopes: std::collections::HashMap<(Entity, bool), usize>,
}

/// Cull consecutive, self-contained rectangle fills in the final paint order.
/// Each block restores its own color, so adjacent blocks share the same transform and clip.
/// Every other command ends the run, including commands that change the backdrop or scope.
fn cull_covered_rects(items: &mut Vec<DisplayItem>) {
    use DisplayItem::{Color, FilledRect, Pop, Push};

    // Keep the search bounded on pages with long runs of unrelated rectangles.
    let mut opaque = smallvec::SmallVec::<[Rect; 8]>::new();
    let mut removed = Vec::new();
    let mut end = items.len();
    while end != 0 {
        let start = end.saturating_sub(4);
        match items[start..end] {
            [Push, Color(color), FilledRect(rect), Pop]
                if rect.width > PixelLength::ZERO && rect.height > PixelLength::ZERO =>
            {
                // Include coincident edges. Painting both antialiased fills can leave a halo
                // even though the opaque fill covers the entire earlier rectangle.
                if opaque.iter().any(|cover| cover.contains_rect(rect)) {
                    removed.push(start..end);
                } else if color.alpha() == 255 && opaque.len() < opaque.inline_size() {
                    opaque.push(rect);
                }
                end = start;
            }
            _ => {
                opaque.clear();
                end -= 1;
            }
        }
    }

    if !removed.is_empty() {
        let mut index = 0;
        items.retain(|_| {
            let keep = removed.last().is_none_or(|range| index < range.start);
            index += 1;
            if removed.last().is_some_and(|range| index == range.end) {
                removed.pop();
            }
            keep
        });
    }
}

impl OrderedPaint {
    /// The index of the scope that commands of `owner` go in: its outer part for what the box
    /// paints itself, else the inner part if it has a clip.
    fn scope(
        &mut self,
        owner: Option<Entity>,
        own: bool,
        scopes: &crate::layout::components::TransformScopes,
    ) -> usize {
        let Some(owner) = owner else { return 0 };
        let clips = scopes
            .boxes
            .get(&owner)
            .is_some_and(|scope| scope.clip.is_some());
        let inner = clips && !own;
        if let Some(&index) = self.scopes.get(&(owner, inner)) {
            return index;
        }
        let parent = if inner {
            self.scope(Some(owner), true, scopes)
        } else {
            self.scope(
                scopes.boxes.get(&owner).and_then(|scope| scope.parent),
                false,
                scopes,
            )
        };
        let index = self.scopes.len() + 1;
        self.scopes.insert((owner, inner), index);
        self.nodes.push((
            parent,
            PaintNode::Scope {
                owner,
                index,
                inner,
            },
        ));
        index
    }

    fn finish(
        mut self,
        commands: &mut [RankedCommand],
        scopes: &crate::layout::components::TransformScopes,
        positions: &ReadStorage<Position>,
        page_index: usize,
        page: Rect,
    ) -> Drawing {
        self.nodes.sort_by_key(|(parent, _)| *parent);
        let mut ranges = vec![0..0; self.scopes.len() + 1];
        for (index, (parent, _)) in self.nodes.iter().enumerate() {
            let range = &mut ranges[*parent];
            if range.is_empty() {
                range.start = index;
            }
            range.end = index + 1;
        }
        let mut surface = DrawSurface {
            items: Vec::with_capacity(commands.len()),
        };
        paint_scope(
            &mut surface,
            0,
            commands,
            &self.nodes,
            &ranges,
            scopes,
            positions,
            page_index,
            page,
        );
        cull_covered_rects(&mut surface.items);
        surface.finish()
    }
}

/// The path that the content of a box with an `overflow` that clips is cut off at: its padding
/// box, with the corners rounded as far as the border radius is (an axis that does not clip is
/// as large as the page can be).
fn overflow_clip_path(
    clip: &crate::layout::components::OverflowClip,
    pos: &Position,
) -> Vec<PathSegment> {
    let border = clip.border;
    let mut rect = Rect {
        x: pos.x + border.left,
        y: pos.y + border.top,
        width: (pos.width - border.left - border.right).max(PixelLength(0.0)),
        height: (pos.height - border.top - border.bottom).max(PixelLength(0.0)),
    };
    let outer = resolve_radii(&clip.radius, pos.width, pos.height);
    let rounded = outer
        .iter()
        .any(|&(rx, ry)| rx.to_px() > 0.0 && ry.to_px() > 0.0);
    // what is not cut off is far away, so the other axis is not cut off either
    const FAR: f32 = 1.0e5;
    if !clip.x {
        rect.x = PixelLength(-FAR);
        rect.width = PixelLength(2.0 * FAR);
    }
    if !clip.y {
        rect.y = PixelLength(-FAR);
        rect.height = PixelLength(2.0 * FAR);
    }
    if !rounded || !clip.x || !clip.y {
        return rect_path(rect);
    }
    // the radii of the padding edge are the ones of the border edge less the width of the borders
    let shrink = |(rx, ry): (PixelLength, PixelLength), dx: PixelLength, dy: PixelLength| {
        let (rx, ry) = ((rx - dx).to_px().max(0.0), (ry - dy).to_px().max(0.0));
        if rx > 0.0 && ry > 0.0 {
            (PixelLength(rx), PixelLength(ry))
        } else {
            (PixelLength(0.0), PixelLength(0.0))
        }
    };
    let inner = [
        shrink(outer[0], border.left, border.top),
        shrink(outer[1], border.right, border.top),
        shrink(outer[2], border.right, border.bottom),
        shrink(outer[3], border.left, border.bottom),
    ];
    rounded_rect_path(rect, fit_radii(inner, rect.width, rect.height))
}

#[allow(clippy::too_many_arguments)]
fn paint_scope(
    surface: &mut DrawSurface,
    scope: usize,
    commands: &mut [RankedCommand],
    nodes: &[(usize, PaintNode)],
    ranges: &[std::ops::Range<usize>],
    scopes: &crate::layout::components::TransformScopes,
    positions: &ReadStorage<Position>,
    page_index: usize,
    page: Rect,
) {
    for (_, node) in &nodes[ranges[scope].clone()] {
        match *node {
            PaintNode::Commands(ref range) => {
                surface.items.extend(
                    commands[range.clone()]
                        .iter_mut()
                        .map(|command| command.item.take().expect("paint command is visited once")),
                );
            }
            PaintNode::Scope {
                owner,
                index,
                inner,
            } => {
                let (matrix, opacity) = scopes
                    .boxes
                    .get(&owner)
                    .zip(positions.get(owner))
                    .map(|(scope, pos)| {
                        let matrix = scope.transform.matrix(
                            &scope.origin,
                            pos.x.to_px(),
                            pos.y.to_px(),
                            pos.width.to_px(),
                            pos.height.to_px(),
                            scope.font_size,
                        );
                        (matrix, scope.opacity)
                    })
                    .unwrap_or((None, 1.0));
                // the inner part of a scope only clips: the transform and the opacity are the
                // ones of the outer part
                let (matrix, opacity) = if inner {
                    (None, 1.0)
                } else {
                    (matrix, opacity)
                };
                if opacity < 1.0 {
                    surface.begin_group(opacity, page);
                }
                // the clip of `overflow`, only where the box is: a box that goes over several pages
                // clips its content on its first page
                let clip_path = scopes
                    .boxes
                    .get(&owner)
                    .and_then(|scope| scope.clip.as_ref())
                    .filter(|_| inner)
                    .zip(positions.get(owner))
                    .filter(|(_, pos)| pos.page == page_index)
                    .map(|(clip, pos)| overflow_clip_path(clip, pos));
                if matrix.is_some() || clip_path.is_some() {
                    surface.save();
                }
                if let Some(matrix) = matrix {
                    surface.transform(matrix);
                }
                let clipped = clip_path.is_some();
                if let Some(path) = clip_path {
                    surface.clip_path(path, false);
                }
                paint_scope(
                    surface, index, commands, nodes, ranges, scopes, positions, page_index, page,
                );
                if matrix.is_some() || clipped {
                    surface.restore();
                }
                if opacity < 1.0 {
                    surface.end_group();
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DisplayList {
    items: Vec<DisplayElement>,
}

impl DisplayList {
    pub fn append(&mut self, item: DisplayItem, entity: Entity) {
        self.items.push(DisplayElement { item, entity })
    }

    /// Append one ordered paint fragment at its stacking position.
    pub fn draw(&mut self, entity: Entity, paint: impl FnOnce(&mut DrawSurface)) {
        let mut surface = DrawSurface::new();
        paint(&mut surface);
        for item in surface.items {
            self.append(item, entity);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        self,
        plan: &PagePlan,
        background_end: usize,
        passes: [(usize, PaintKind); 5],
        scopes: &crate::layout::components::TransformScopes,
        positions: &ReadStorage<Position>,
        page_index: usize,
        page: Rect,
    ) -> Drawing {
        let plan = PlannedOrder::new(plan);
        let keys = || {
            std::iter::repeat_n(None, background_end).chain(
                passes
                    .into_iter()
                    .scan(background_end, |start, (end, kind)| {
                        let count = end - *start;
                        *start = end;
                        Some(std::iter::repeat_n(Some(kind), count))
                    })
                    .flatten(),
            )
        };
        debug_assert_eq!(passes[4].0, self.items.len());
        let strict = cfg!(debug_assertions) || std::env::var_os("UMBRUCH_STRICT_PAINT").is_some();
        let mut uncovered = 0;
        let mut items: Vec<_> = self
            .items
            .into_iter()
            .zip(keys())
            .map(|(element, kind)| {
                let (rank, scope) = match kind {
                    // the backgrounds of the page and of the canvas are behind everything
                    None => (i64::MIN, None),
                    Some(kind) => match plan.0.get(&(kind, element.entity)) {
                        Some(&(rank, scope)) => (rank as i64, scope),
                        None => {
                            // Every paintable has a fragment, and the plan has the fragments of
                            // the page. What does not is a bug of the layout: it is painted on top
                            // of the page (and a test says so).
                            uncovered += 1;
                            assert!(
                                !strict,
                                "page {page_index}: {kind:?} of entity {} is not in the paint order",
                                element.entity.id()
                            );
                            (i64::MAX, None)
                        }
                    },
                };
                // the background and border of a box are not cut off by its own `overflow`
                let own = kind == Some(PaintKind::Decoration) && scope == Some(element.entity);
                RankedCommand {
                    rank,
                    scope,
                    own,
                    item: Some(element.item),
                }
            })
            .collect();
        if uncovered > 0 {
            log::warn!(
                "page {page_index}: {uncovered} paintables are not in the paint order of the page"
            );
        }
        items.sort_by_key(|command| command.rank);
        let mut paint = OrderedPaint::default();
        let mut start = 0;
        while start < items.len() {
            let (scope, own) = (items[start].scope, items[start].own);
            let mut end = start + 1;
            while end < items.len() && items[end].scope == scope && items[end].own == own {
                end += 1;
            }
            let parent = paint.scope(scope, own, scopes);
            paint.nodes.push((parent, PaintNode::Commands(start..end)));
            start = end;
        }
        paint.finish(&mut items, scopes, positions, page_index, page)
    }

    fn stroked_line(
        &mut self,
        start: Point,
        end: Point,
        width: PixelLength,
        color: PaintColor,
        entity: Entity,
    ) {
        self.draw(entity, |surface| {
            surface.save();
            surface.stroke_color(color);
            surface.line_string(vec![start, end], width);
            surface.restore();
        });
    }

    /// Paints a side of the border of a box as bands that end at the diagonals through the
    /// corners, where the sides meet in different tones. `edges` are the sides of the border box
    /// (`xmin`, `ymin`, `xmax`, `ymax`) and `widths` the widths of the borders (top, right,
    /// bottom, left). The bands are the parts of the width of the side that are given as
    /// fractions, from the outside to the inside, with the colour of each.
    #[allow(clippy::too_many_arguments)]
    fn border_bands(
        &mut self,
        side: Side,
        edges: (PixelLength, PixelLength, PixelLength, PixelLength),
        widths: (PixelLength, PixelLength, PixelLength, PixelLength),
        bands: &[(f32, f32, PaintColor)],
        entity: Entity,
    ) {
        let (xmin, ymin, xmax, ymax) = edges;
        let (top, right, bottom, left) = widths;
        // the corners of the box inside of the border edge, `f` of the way to the padding edge
        let inset = |f: f32| {
            (
                xmin + left * f,
                ymin + top * f,
                xmax - right * f,
                ymax - bottom * f,
            )
        };
        for &(from, to, color) in bands {
            let (x0, y0, x1, y1) = inset(from);
            let (ix0, iy0, ix1, iy1) = inset(to);
            let p = Point::new;
            let quad = match side {
                Side::Top => [p(x0, y0), p(x1, y0), p(ix1, iy0), p(ix0, iy0)],
                Side::Right => [p(x1, y0), p(x1, y1), p(ix1, iy1), p(ix1, iy0)],
                Side::Bottom => [p(x1, y1), p(x0, y1), p(ix0, iy1), p(ix1, iy1)],
                Side::Left => [p(x0, y1), p(x0, y0), p(ix0, iy0), p(ix0, iy1)],
            };
            let path = vec![
                PathSegment::MoveTo(quad[0]),
                PathSegment::LineTo(quad[1]),
                PathSegment::LineTo(quad[2]),
                PathSegment::LineTo(quad[3]),
                PathSegment::Close,
            ];
            self.draw(entity, |surface| {
                surface.save();
                surface.fill_color(color);
                surface.fill_path(path, false);
                surface.restore();
            });
        }
    }

    /// The bands of the border of one side of a box with the styles that have several (`double`,
    /// `groove`, `ridge`) or two tones (`inset`, `outset`), as `border_bands` takes them, if the
    /// style is one of these.
    fn toned_bands(
        side: Side,
        width: PixelLength,
        color: PaintColor,
        style: BorderStyle,
    ) -> Option<Vec<(f32, f32, PaintColor)>> {
        let (light, dark) = border_tones(color);
        Some(match style {
            BorderStyle::Double if width.to_px() >= 3.0 => {
                vec![(0.0, 1.0 / 3.0, color), (2.0 / 3.0, 1.0, color)]
            }
            BorderStyle::Inset | BorderStyle::Outset => {
                vec![(0.0, 1.0, single_tone(style, side, color))]
            }
            BorderStyle::Groove | BorderStyle::Ridge if width.to_px() >= 2.0 => {
                let outer_is_dark = side.is_top_left() == (style == BorderStyle::Groove);
                let (outer, inner) = if outer_is_dark {
                    (dark, light)
                } else {
                    (light, dark)
                };
                vec![(0.0, 0.5, outer), (0.5, 1.0, inner)]
            }
            _ => return None,
        })
    }

    /// Paints a straight border of `side` along the line from `start` to `end`, which is on an
    /// axis, as wide as `width` and centered on the line, in the `style`.
    #[allow(clippy::too_many_arguments)]
    pub fn border_line(
        &mut self,
        side: Side,
        start: Point,
        end: Point,
        width: PixelLength,
        color: PaintColor,
        style: BorderStyle,
        entity: Entity,
    ) {
        let w = width.to_px();
        // (a fully transparent border is not painted; the box has the space for it)
        if w <= 0.0 || !style.is_visible() || color.alpha() == 0 {
            return;
        }
        let (nx, ny) = side.outward();
        // a line moved by `offset` away from the box
        let stroke = |this: &mut Self, offset: f32, thickness: f32, color: PaintColor| {
            let shift = |p: Point| {
                Point::new(
                    p.x + PixelLength(nx * offset),
                    p.y + PixelLength(ny * offset),
                )
            };
            this.stroked_line(
                shift(start),
                shift(end),
                PixelLength(thickness),
                color,
                entity,
            );
        };
        let (a, b) = (
            (start.x.to_px(), start.y.to_px()),
            (end.x.to_px(), end.y.to_px()),
        );
        let (light, dark) = border_tones(color);
        match style {
            BorderStyle::None | BorderStyle::Hidden => {}
            BorderStyle::Solid => stroke(self, 0.0, w, color),
            // a third of the width for each line and for the gap, if that is wide enough to see
            BorderStyle::Double if w >= 3.0 => {
                stroke(self, w / 3.0, w / 3.0, color);
                stroke(self, -w / 3.0, w / 3.0, color);
            }
            BorderStyle::Double => stroke(self, 0.0, w, color),
            BorderStyle::Inset | BorderStyle::Outset => {
                stroke(self, 0.0, w, single_tone(style, side, color))
            }
            // a groove is dark on the outside at the top and left, light on the outside at
            // the bottom and right, and a ridge the other way round
            BorderStyle::Groove | BorderStyle::Ridge => {
                if w < 2.0 {
                    stroke(
                        self,
                        0.0,
                        w,
                        single_tone(
                            if style == BorderStyle::Groove {
                                BorderStyle::Inset
                            } else {
                                BorderStyle::Outset
                            },
                            side,
                            color,
                        ),
                    );
                } else {
                    let outer_is_dark = side.is_top_left() == (style == BorderStyle::Groove);
                    let (outer, inner) = if outer_is_dark {
                        (dark, light)
                    } else {
                        (light, dark)
                    };
                    stroke(self, w / 4.0, w / 2.0, outer);
                    stroke(self, -w / 4.0, w / 2.0, inner);
                }
            }
            BorderStyle::Dashed | BorderStyle::Dotted => {
                let path = if style == BorderStyle::Dashed {
                    dashes_path(a, b, w)
                } else {
                    dots_path(a, b, w)
                };
                self.draw(entity, |surface| {
                    surface.save();
                    surface.fill_color(color);
                    surface.fill_path(path, false);
                    surface.restore();
                });
            }
        }
    }

    /// Paints the background colour and the gradients, clipped to the (rounded) border box
    /// `clip`. The colour is only painted here when the gradients are blended; it is the
    /// caller's job otherwise.
    fn blended_background(
        &mut self,
        bbox: Rect,
        color: PaintColor,
        layers: &[Layer],
        clip: &[PathSegment],
        entity: Entity,
    ) {
        let gradients = layers
            .iter()
            .filter_map(|layer| match layer {
                Layer::Gradient(layer) => Some(layer.clone()),
                Layer::Image { .. } => None,
            })
            .collect();
        self.draw(entity, |surface| {
            surface.blend_group(BlendGroup {
                clip: clip.to_vec(),
                bbox,
                color,
                layers: gradients,
            });
        });
        // the images are not part of the group, so they are not blended: they go over it
        let images: Vec<Layer> = layers
            .iter()
            .filter(|layer| matches!(layer, Layer::Image { .. }))
            .cloned()
            .collect();
        self.gradients(&images, Some((clip, bbox)), entity);
    }

    /// Paints an outer `box-shadow` of the border box `rect` with the radii `radii`: below the box
    /// and not inside of it.
    ///
    /// The blur is a Gaussian with the standard deviation half the blur radius. It is painted as
    /// a stack of shapes of one colour that grow by the blur radius from the inside out, with the
    /// transparency chosen so that the layers add up to the edge profile of the Gaussian. This is
    /// vector graphics, with no raster image and no soft mask.
    fn box_shadow(
        &mut self,
        rect: Rect,
        radii: [(PixelLength, PixelLength); 4],
        shadow: &crate::style::properties::computed::BoxShadow,
        color: PaintColor,
        entity: Entity,
    ) {
        if color.alpha() == 0 {
            return;
        }
        let blur = shadow.blur.max(0.0);
        let layers = if blur > 0.0 {
            ((blur * 2.0).ceil() as usize).clamp(4, 32)
        } else {
            1
        };
        let source = f32::from(color.alpha()) / 255.0;
        // the area the shadow can reach, outside of which the clip is a hole around the box
        let reach = blur + shadow.spread.max(0.0) + shadow.x.abs().max(shadow.y.abs()) + 1.0;
        let outer = Rect {
            x: rect.x - PixelLength(reach),
            y: rect.y - PixelLength(reach),
            width: rect.width + PixelLength(2.0 * reach),
            height: rect.height + PixelLength(2.0 * reach),
        };
        let mut hole = rect_path(outer);
        hole.extend(rounded_rect_path(rect, radii));

        self.draw(entity, |surface| {
            surface.save();
            surface.clip_path(hole, true);
            // the edge profile: the share of the colour at `distance` outside of the edge
            let profile =
                |distance: f32| 0.5 * erfc(distance / (blur / 2.0 * std::f32::consts::SQRT_2));
            // `achieved` is what the layers painted so far add up to, with the transparency of every
            // one rounded to 8 bits: the error of a layer is made good by the next ones
            let mut achieved = 0.0_f32;
            for layer in 0..layers {
                // from the outermost layer to the innermost: its edge is `offset` outside of the
                // edge of the shadow, and it reaches `step` inward from there
                let (offset, target) = if blur > 0.0 {
                    let step = 2.0 * blur / layers as f32;
                    let offset = blur - step * layer as f32;
                    (offset, profile(offset - step / 2.0))
                } else {
                    (0.0, 1.0)
                };
                let wanted = target * source;
                let needed = if achieved < 1.0 {
                    1.0 - (1.0 - wanted) / (1.0 - achieved)
                } else {
                    0.0
                };
                let alpha = (needed * 255.0).round().clamp(0.0, 255.0) as u8;
                achieved = 1.0 - (1.0 - achieved) * (1.0 - f32::from(alpha) / 255.0);
                let outset = shadow.spread + offset;
                let width = rect.width.to_px() + 2.0 * outset;
                let height = rect.height.to_px() + 2.0 * outset;
                if alpha == 0 || width <= 0.0 || height <= 0.0 {
                    continue;
                }
                let layer_rect = Rect {
                    x: rect.x + PixelLength(shadow.x - outset),
                    y: rect.y + PixelLength(shadow.y - outset),
                    width: PixelLength(width),
                    height: PixelLength(height),
                };
                // the corners grow with the shadow, but a square corner stays square
                let grow = |(rx, ry): (PixelLength, PixelLength)| {
                    if rx.to_px() <= 0.0 || ry.to_px() <= 0.0 {
                        (PixelLength(0.0), PixelLength(0.0))
                    } else {
                        (
                            PixelLength((rx.to_px() + outset).max(0.0)),
                            PixelLength((ry.to_px() + outset).max(0.0)),
                        )
                    }
                };
                let grown = [
                    grow(radii[0]),
                    grow(radii[1]),
                    grow(radii[2]),
                    grow(radii[3]),
                ];
                let fitted = fit_radii(grown, layer_rect.width, layer_rect.height);
                let color = color.with_alpha(alpha);
                surface.save();
                surface.fill_color(color);
                surface.fill_path(rounded_rect_path(layer_rect, fitted), false);
                surface.restore();
            }
            surface.restore();
        });
    }

    /// Paints the background of a style over a rectangle, behind everything else.
    fn page_background(&mut self, style: &ComputedValues, rect: Rect, entity: Entity) {
        let color =
            crate::style::properties::color::color_to_paint(style.background.background_color);
        let gradients = background_gradients(style, rect, rect, rect);
        if gradients
            .iter()
            .any(|layer| layer.blend() != BlendMode::Normal)
        {
            self.blended_background(rect, color, &gradients, &rect_path(rect), entity);
            return;
        }
        if color != PaintColor::transparent() {
            self.draw(entity, |surface| {
                surface.save();
                surface.fill_color(color);
                surface.fill_rect(rect);
                surface.restore();
            });
        }
        self.gradients(&gradients, None, entity);
    }

    /// Paints gradients, clipped to the (rounded) border box `clip`.
    fn gradients(
        &mut self,
        gradients: &[Layer],
        clip: Option<(&[PathSegment], Rect)>,
        entity: Entity,
    ) {
        for layer in gradients {
            let layer_clip = match layer {
                Layer::Gradient(GradientLayer { clip, .. }) | Layer::Image { clip, .. } => *clip,
            };
            self.draw(entity, |surface| {
                surface.save();
                surface.clip_path(
                    clip.map_or_else(|| rect_path(layer_clip), |(path, _)| path.to_vec()),
                    false,
                );
                match layer {
                    Layer::Gradient(GradientLayer { gradient, .. }) => {
                        let mut gradient = gradient.clone();
                        gradient.clip |= clip.is_some_and(|(_, bounds)| bounds != layer_clip);
                        surface.gradient(gradient);
                    }
                    Layer::Image { image, tiles, .. } => {
                        for &rect in tiles {
                            surface.image(rect, image.clone());
                        }
                    }
                }
                surface.restore();
            });
        }
    }

    /// Paints the background and borders of a box with rounded corners. `outer` are the radii
    /// of the border edge, the radii of the padding edge are derived from them.
    #[allow(clippy::too_many_arguments)]
    fn rounded_decoration(
        &mut self,
        rect: Rect,
        outer: [(PixelLength, PixelLength); 4],
        border: EdgeValues<PixelLength>,
        border_color: EdgeValues<PaintColor>,
        background_color: PaintColor,
        gradients: &[Layer],
        entity: Entity,
    ) {
        let zero = PixelLength(0.0);
        let outer_path = rounded_rect_path(rect, outer);

        let blended = gradients
            .iter()
            .any(|layer| layer.blend() != BlendMode::Normal);
        if blended {
            self.blended_background(rect, background_color, gradients, &outer_path, entity);
        } else if background_color != PaintColor::transparent() {
            self.draw(entity, |surface| {
                surface.save();
                surface.fill_color(background_color);
                surface.fill_path(outer_path.clone(), false);
                surface.restore();
            });
        }
        if !blended {
            self.gradients(gradients, Some((&outer_path, rect)), entity);
        }

        if border.top <= zero
            && border.bottom <= zero
            && border.left <= zero
            && border.right <= zero
        {
            return;
        }

        // the padding edge: the radii shrink by the width of the adjacent borders
        let inner_rect = Rect {
            x: rect.x + border.left,
            y: rect.y + border.top,
            width: (rect.width - border.left - border.right).max(zero),
            height: (rect.height - border.top - border.bottom).max(zero),
        };
        let shrink = |(rx, ry): (PixelLength, PixelLength), bx: PixelLength, by: PixelLength| {
            ((rx - bx).max(zero), (ry - by).max(zero))
        };
        let inner = [
            shrink(outer[0], border.left, border.top),
            shrink(outer[1], border.right, border.top),
            shrink(outer[2], border.right, border.bottom),
            shrink(outer[3], border.left, border.bottom),
        ];
        let mut ring = outer_path;
        ring.extend(rounded_rect_path(inner_rect, inner));

        let uniform = border.top == border.bottom
            && border.top == border.left
            && border.top == border.right
            && border_color.top == border_color.bottom
            && border_color.top == border_color.left
            && border_color.top == border_color.right;
        if uniform {
            self.draw(entity, |surface| {
                surface.save();
                surface.fill_color(border_color.top);
                surface.fill_path(ring, true);
                surface.restore();
            });
            return;
        }

        // Every side is painted into the ring, clipped to the region between the diagonals
        // through the corners of the border edge and the padding edge.
        let p = Point::new;
        let (ox0, oy0, ox1, oy1) = (rect.x, rect.y, rect.xmax(), rect.ymax());
        let (ix0, iy0, ix1, iy1) = (
            inner_rect.x,
            inner_rect.y,
            inner_rect.xmax(),
            inner_rect.ymax(),
        );
        let wedge = |pts: [Point; 4]| {
            vec![
                PathSegment::MoveTo(pts[0]),
                PathSegment::LineTo(pts[1]),
                PathSegment::LineTo(pts[2]),
                PathSegment::LineTo(pts[3]),
                PathSegment::Close,
            ]
        };
        let sides = [
            (
                border.top,
                border_color.top,
                [p(ox0, oy0), p(ox1, oy0), p(ix1, iy0), p(ix0, iy0)],
            ),
            (
                border.right,
                border_color.right,
                [p(ox1, oy0), p(ox1, oy1), p(ix1, iy1), p(ix1, iy0)],
            ),
            (
                border.bottom,
                border_color.bottom,
                [p(ox1, oy1), p(ox0, oy1), p(ix0, iy1), p(ix1, iy1)],
            ),
            (
                border.left,
                border_color.left,
                [p(ox0, oy1), p(ox0, oy0), p(ix0, iy0), p(ix0, iy1)],
            ),
        ];
        for (width, color, pts) in sides {
            if width <= zero {
                continue;
            }
            self.draw(entity, |surface| {
                surface.save();
                surface.clip_path(ring.clone(), true);
                surface.clip_path(wedge(pts), false);
                surface.fill_color(color);
                surface.fill_rect(rect);
                surface.restore();
            });
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PrintPage {
    pub display_list: Drawing,
    pub width: PixelLength,
    pub height: PixelLength,
    pub content_rect: Rect,
}

pub struct PrintPages {
    pub font_map: crate::layout::FontMap,
    pub pages: Vec<PrintPage>,
    /// All hyperlinks in the document, in page order.
    pub hyperlinks: Vec<Hyperlink>,
    /// The headings of the document, in document order (the bookmarks of the PDF).
    pub outline: Vec<crate::layout::components::OutlineEntry>,
    /// Where the elements with an `id` start (the named destinations of the PDF).
    pub named_destinations:
        std::collections::BTreeMap<String, crate::layout::components::GoToDestination>,
    /// The ranges of pages that have the same kind of label (empty if the labels are the
    /// numbers of the pages).
    pub page_labels: Vec<crate::layout::margin_boxes::PageLabelRange>,
    /// The logical structure of the document (tagged PDF).
    pub structure: crate::tagging::StructureTree,
    /// The content of the `foreignObject` elements of SVG images, laid out like small pages, by
    /// the handle of the element.
    pub islands: Vec<PrintPage>,
}

/// The content of the `foreignObject` elements, a resource of the world of the document.
#[derive(Default)]
pub struct IslandPages(pub Vec<PrintPage>);

impl PrintPages {
    pub fn append_page(&mut self, page: PrintPage) {
        self.pages.push(page)
    }
}

#[derive(Debug, Default)]
pub struct DisplayDecoration {
    pub display_list: DisplayList,
    pub bitset: specs::BitSet,
    /// The element whose background is the background of the canvas. It is painted behind the
    /// pages and not again in the box of the element.
    pub canvas_source: Option<Entity>,
    /// Paints the collapsed borders of the table parts and nothing else. They are a layer of their
    /// own in the order of painting (in front of everything that the table contains that is painted
    /// with the backgrounds), so they are not drawn with the background of the part.
    pub collapsed_borders: bool,
}

/// The borders of a part of a table with collapsing borders, centered on the edges of its
/// border box.
fn collapsed_border_lines(
    list: &mut DisplayList,
    edges: crate::layout::components::EdgeValues<crate::layout::components::CollapsedEdge>,
    border_box: Rect,
    entity: Entity,
) {
    use PixelLength as Px;
    let (xmin, ymin) = (border_box.x, border_box.y);
    let (xmax, ymax) = (
        border_box.x + border_box.width,
        border_box.y + border_box.height,
    );
    let lines = [
        (Side::Top, edges.top, (xmin, ymin), (xmax, ymin)),
        (Side::Bottom, edges.bottom, (xmin, ymax), (xmax, ymax)),
        (Side::Left, edges.left, (xmin, ymin), (xmin, ymax)),
        (Side::Right, edges.right, (xmax, ymin), (xmax, ymax)),
    ];
    for (side, edge, (x1, y1), (x2, y2)) in lines {
        if !edge.paint || edge.width <= Px(0.0) {
            continue;
        }
        let (start, end) = if y1 == y2 {
            (
                Point::new(x1 - edge.extend_start, y1),
                Point::new(x2 + edge.extend_end, y2),
            )
        } else {
            (
                Point::new(x1, y1 - edge.extend_start),
                Point::new(x2, y2 + edge.extend_end),
            )
        };
        list.border_line(side, start, end, edge.width, edge.color, edge.style, entity);
    }
}

impl<'a> System<'a> for DisplayDecoration {
    type SystemData = (
        Entities<'a>,
        ReadStorage<'a, Position>,
        ReadStorage<'a, Decoration>,
        ReadStorage<'a, crate::layout::components::Fragmented>,
        ReadStorage<'a, ComputedValues>,
        ReadStorage<'a, DecorationFragment>,
    );

    fn run(
        &mut self,
        (entities, positions, decorations, fragmented, styles, fragments): Self::SystemData,
    ) {
        for (
            entity,
            &Position {
                x,
                y,
                width,
                height,
                ..
            },
            deco,
            _,
            _,
        ) in (
            &entities,
            &positions,
            &decorations,
            &self.bitset,
            !&fragmented,
        )
            .join()
        {
            use PixelLength as Px;

            let &Decoration {
                padding,
                border,
                background_color,
                border_color,
                border_style,
                collapsed,
                ..
            } = deco;

            let border_box = Rect {
                x: x - padding.left - border.left,
                y: y - padding.top - border.top,
                width: width + padding.left + padding.right + border.left + border.right,
                height: height + padding.top + padding.bottom + border.top + border.bottom,
            };
            // the images of a fragment of a box that is split across pages are those of the box
            let style_entity = fragments.get(entity).map_or(entity, |fragment| fragment.0);
            // `visibility: hidden` keeps the room of the box and paints nothing of it
            if styles
                .get(style_entity)
                .is_some_and(|style| !style.appearance.visibility.is_visible())
            {
                continue;
            }
            if self.collapsed_borders {
                if let Some(edges) = collapsed {
                    collapsed_border_lines(&mut self.display_list, edges, border_box, entity);
                }
                continue;
            }
            let propagated = self.canvas_source == Some(style_entity);
            let background_color = if propagated {
                PaintColor::transparent()
            } else {
                background_color
            };
            let gradients = styles
                .get(style_entity)
                .map(|style| {
                    let padding_box = Rect {
                        x: x - padding.left,
                        y: y - padding.top,
                        width: width + padding.left + padding.right,
                        height: height + padding.top + padding.bottom,
                    };
                    let content_box = Rect {
                        x,
                        y,
                        width,
                        height,
                    };
                    background_gradients(style, padding_box, border_box, content_box)
                })
                .filter(|_| !propagated)
                .unwrap_or_default();
            if let Some(style) = styles.get(style_entity) {
                // the shadows, the first on top: so the last is painted first
                let radii = resolve_radii(&deco.radius, border_box.width, border_box.height);
                for shadow in style
                    .effects
                    .box_shadow
                    .iter()
                    .rev()
                    .filter(|shadow| !shadow.inset)
                {
                    use crate::style::properties::computed::Color;
                    let color = match shadow.color {
                        Color::CurrentColor => {
                            crate::style::properties::color::color_to_paint(style.appearance.color)
                        }
                        color => crate::style::properties::color::color_to_paint(color),
                    };
                    self.display_list
                        .box_shadow(border_box, radii, shadow, color, entity);
                }
            }
            if collapsed.is_none() && deco.radius.is_rounded() {
                let outer = resolve_radii(&deco.radius, border_box.width, border_box.height);
                if outer
                    .iter()
                    .any(|&(rx, ry)| rx.to_px() > 0.0 && ry.to_px() > 0.0)
                {
                    // the sides of a rounded border are filled with one colour: the styles that
                    // have a pattern or two tones are drawn solid, `inset` and `outset` keep
                    // their tones
                    let border_color = EdgeValues {
                        top: single_tone(border_style.top, Side::Top, border_color.top),
                        bottom: single_tone(border_style.bottom, Side::Bottom, border_color.bottom),
                        left: single_tone(border_style.left, Side::Left, border_color.left),
                        right: single_tone(border_style.right, Side::Right, border_color.right),
                    };
                    self.display_list.rounded_decoration(
                        border_box,
                        outer,
                        border,
                        border_color,
                        background_color,
                        &gradients,
                        entity,
                    );
                    continue;
                }
            }

            let blended = gradients
                .iter()
                .any(|layer| layer.blend() != BlendMode::Normal);
            if blended {
                self.display_list.blended_background(
                    border_box,
                    background_color,
                    &gradients,
                    &rect_path(border_box),
                    entity,
                );
            } else if background_color != PaintColor::transparent() {
                // the colour is clipped to the box of the last layer's `background-clip`
                let clip = styles
                    .get(style_entity)
                    .and_then(|style| {
                        // the clip of the bottom-most layer
                        let layers = style.background.background_image.len().max(1);
                        let clips = &style.background.background_clip;
                        clips.get((layers - 1) % clips.len().max(1)).copied()
                    })
                    .unwrap_or_default();
                let clip_rect = match clip {
                    BackgroundBox::BorderBox => border_box,
                    BackgroundBox::PaddingBox => Rect {
                        x: x - padding.left,
                        y: y - padding.top,
                        width: width + padding.left + padding.right,
                        height: height + padding.top + padding.bottom,
                    },
                    BackgroundBox::ContentBox => Rect {
                        x,
                        y,
                        width,
                        height,
                    },
                };
                self.display_list.draw(entity, |surface| {
                    surface.save();
                    surface.fill_color(background_color);
                    surface.fill_rect(clip_rect);
                    surface.restore();
                });
            }
            if !blended {
                self.display_list.gradients(&gradients, None, entity);
            }

            let xmin = x - padding.left - border.left;
            let xmax = x + width + padding.right + border.right;
            let ymin = y - padding.top - border.top;
            let ymax = y + height + padding.bottom + border.bottom;

            if collapsed.is_some() {
                // (the borders of the parts of a table with collapsing borders are painted later)
                continue;
            }

            let hbt = border.top / 2.0;
            let hbb = border.bottom / 2.0;
            let hbl = border.left / 2.0;
            let hbr = border.right / 2.0;

            // the left and right borders of a pattern leave the corners to the top and the
            // bottom, which would have dots and dashes on top of each other
            let patterned =
                |style: BorderStyle| matches!(style, BorderStyle::Dashed | BorderStyle::Dotted);
            let corner =
                |style: BorderStyle, width: Px| if patterned(style) { width } else { Px(0.0) };

            let edges = (xmin, ymin, xmax, ymax);
            let widths = (border.top, border.right, border.bottom, border.left);
            let sides = [
                (
                    Side::Top,
                    Point::new(xmin, ymin + hbt),
                    Point::new(xmax, ymin + hbt),
                    border.top,
                    border_color.top,
                    border_style.top,
                ),
                (
                    Side::Bottom,
                    Point::new(xmin, ymax - hbb),
                    Point::new(xmax, ymax - hbb),
                    border.bottom,
                    border_color.bottom,
                    border_style.bottom,
                ),
                (
                    Side::Left,
                    Point::new(xmin + hbl, ymin + corner(border_style.left, border.top)),
                    Point::new(xmin + hbl, ymax - corner(border_style.left, border.bottom)),
                    border.left,
                    border_color.left,
                    border_style.left,
                ),
                (
                    Side::Right,
                    Point::new(xmax - hbr, ymin + corner(border_style.right, border.top)),
                    Point::new(xmax - hbr, ymax - corner(border_style.right, border.bottom)),
                    border.right,
                    border_color.right,
                    border_style.right,
                ),
            ];
            for (side, start, end, width, color, style) in sides {
                if width <= Px(0.0) {
                    continue;
                }
                match DisplayList::toned_bands(side, width, color, style) {
                    Some(bands) => self
                        .display_list
                        .border_bands(side, edges, widths, &bands, entity),
                    None => self
                        .display_list
                        .border_line(side, start, end, width, color, style, entity),
                }
            }
        }
    }
}

pub struct DisplayText {
    pub display_list: DisplayList,
    pub bitset: specs::BitSet,
}

impl<'a> System<'a> for DisplayText {
    type SystemData = (
        Entities<'a>,
        ReadStorage<'a, Position>,
        WriteStorage<'a, Paragraph>,
    );

    /// Paints the paragraphs of the page in the logical order of their content (the order of
    /// the structure tree), so that extractors that follow the content stream read the text in
    /// order. Formulas inside a line are painted where they appear in it (see
    /// [`TextOperator::Embed`]).
    ///
    /// The paragraphs move from the world into the display list: the text of a document is
    /// large, and the world does not need it afterwards.
    fn run(&mut self, (entities, positions, mut paragraphs): Self::SystemData) {
        let on_page: Vec<Entity> = (&entities, &positions, &paragraphs, &self.bitset)
            .join()
            .map(|(entity, ..)| entity)
            .collect();

        let embedded: std::collections::HashSet<Entity> = on_page
            .iter()
            .filter_map(|&entity| paragraphs.get(entity))
            .flat_map(|paragraph| paragraph.ops.iter())
            .filter_map(|op| match op {
                TextOperator::Embed { entity, .. } => Some(*entity),
                _ => None,
            })
            .collect();

        let mut ordered: Vec<(Option<(u32, u32)>, Entity, &Position, Paragraph)> = vec![];
        for entity in on_page {
            if embedded.contains(&entity) {
                continue;
            }
            let (Some(pos), Some(paragraph)) = (positions.get(entity), paragraphs.remove(entity))
            else {
                continue;
            };
            let paragraph = resolve_embeds(paragraph, &mut paragraphs, &self.bitset);
            ordered.push((logical_position(&paragraph), entity, pos, paragraph));
        }
        // content without a tag (artifacts like running headers) first, in their old order
        ordered.sort_by_key(|(key, ..)| *key);

        for (_, entity, _pos, mut paragraph) in ordered {
            // the colour glyphs go over the text of the paragraph
            let color_glyphs = std::mem::take(&mut paragraph.color_glyphs);
            self.display_list
                .append(DisplayItem::Paragraph(paragraph), entity);
            for glyph in color_glyphs {
                self.display_list.append(
                    DisplayItem::ColorGlyph(Box::new(ColorGlyphItem {
                        origin: Point {
                            x: glyph.x,
                            y: glyph.baseline,
                        },
                        size: glyph.size,
                        font: glyph.font,
                        glyph: glyph.glyph,
                        color: glyph.color,
                    })),
                    entity,
                );
            }
        }
    }
}

/// The content slot and offset of the first tagged content of a paragraph.
fn logical_position(paragraph: &Paragraph) -> Option<(u32, u32)> {
    paragraph.ops.iter().find_map(|op| match op {
        TextOperator::BeginTag(tag) => Some((tag.slot, tag.offset)),
        _ => None,
    })
}

/// Replaces the [`TextOperator::Embed`] placeholders of a paragraph by the operators of the
/// embedded paragraphs, which move out of `paragraphs`.
fn resolve_embeds(
    paragraph: Paragraph,
    paragraphs: &mut WriteStorage<Paragraph>,
    page: &specs::BitSet,
) -> Paragraph {
    if !paragraph
        .ops
        .iter()
        .any(|op| matches!(op, TextOperator::Embed { .. }))
    {
        return paragraph;
    }
    let Paragraph {
        start_pos,
        mut ops,
        mut color_glyphs,
    } = paragraph;
    let old_ops = ops.take_ops();
    ops.reserve(old_ops.len());
    for op in old_ops {
        match op {
            TextOperator::Embed { entity, x, y } => {
                if page.contains(entity.id())
                    && let Some(embedded) = paragraphs.remove(entity)
                {
                    ops.append(embedded.ops);
                    color_glyphs.extend(embedded.color_glyphs);
                }
                ops.push(TextOperator::SetTransform(TransformMatrix::translation(
                    x, y,
                )));
            }
            op => ops.push(op),
        }
    }
    Paragraph {
        start_pos,
        ops,
        color_glyphs,
    }
}

/// Where the image of a replaced element is painted in its content box with `object-fit` and
/// `object-position`, and whether it sticks out of the box and so has to be clipped.
/// https://www.w3.org/TR/css-images-3/#the-object-fit
pub(crate) fn object_rect(
    fit: ObjectFit,
    position: Option<&BackgroundPosition<LengthPercentage>>,
    natural: (f32, f32),
    content: Rect,
) -> (Rect, bool) {
    let (natural_width, natural_height) = natural;
    let (box_width, box_height) = (content.width.to_px(), content.height.to_px());
    if fit == ObjectFit::Fill || !(natural_width > 0.0 && natural_height > 0.0) {
        return (content, false);
    }
    let contain = (box_width / natural_width).min(box_height / natural_height);
    let scale = match fit {
        ObjectFit::Fill => unreachable!(),
        ObjectFit::Contain => contain,
        ObjectFit::Cover => (box_width / natural_width).max(box_height / natural_height),
        ObjectFit::None => 1.0,
        ObjectFit::ScaleDown => contain.min(1.0),
    };
    let (width, height) = (natural_width * scale, natural_height * scale);
    let (x, y) = match position {
        Some(position) => (
            position.x.absolute(PixelLength(box_width - width)).to_px(),
            position
                .y
                .absolute(PixelLength(box_height - height))
                .to_px(),
        ),
        None => ((box_width - width) / 2.0, (box_height - height) / 2.0),
    };
    let rect = Rect {
        x: PixelLength(content.x.to_px() + x),
        y: PixelLength(content.y.to_px() + y),
        width: PixelLength(width),
        height: PixelLength(height),
    };
    let sticks_out =
        x < -0.01 || y < -0.01 || x + width > box_width + 0.01 || y + height > box_height + 0.01;
    (rect, sticks_out)
}

/// Paints the images of `<img>` elements, into their content boxes.
pub struct DisplayImages {
    pub display_list: DisplayList,
    pub bitset: specs::BitSet,
}

impl<'a> System<'a> for DisplayImages {
    type SystemData = (
        Entities<'a>,
        ReadStorage<'a, Position>,
        ReadStorage<'a, ImageBox>,
        ReadStorage<'a, ComputedValues>,
    );

    fn run(&mut self, (entities, positions, images, styles): Self::SystemData) {
        for (entity, pos, image, _) in (&entities, &positions, &images, &self.bitset).join() {
            if pos.width.to_px() <= 0.0 || pos.height.to_px() <= 0.0 {
                continue;
            }
            if styles
                .get(entity)
                .is_some_and(|style| !style.appearance.visibility.is_visible())
            {
                continue;
            }
            let content = Rect {
                x: pos.x,
                y: pos.y,
                width: pos.width,
                height: pos.height,
            };
            let (fit, position) = styles
                .get(entity)
                .map(|style| (style.box_.object_fit, Some(&style.box_.object_position)))
                .unwrap_or_default();
            let (rect, clipped) = object_rect(fit, position, image.image.size(), content);
            self.display_list.draw(entity, |surface| {
                if clipped {
                    surface.save();
                    surface.clip_path(rect_path(content), false);
                }
                surface.image(rect, image.image.clone());
                if clipped {
                    surface.restore();
                }
            });
        }
    }
}

pub struct DisplayVectorGraphics {
    pub display_list: DisplayList,
    pub bitset: specs::BitSet,
}

impl<'a> System<'a> for DisplayVectorGraphics {
    type SystemData = (
        Entities<'a>,
        ReadStorage<'a, Position>,
        ReadStorage<'a, VectorGraphics>,
        ReadStorage<'a, ComputedValues>,
    );

    fn run(&mut self, (entities, positions, vector_graphics, styles): Self::SystemData) {
        for (entity, _pos, vector_graphic, _) in
            (&entities, &positions, &vector_graphics, &self.bitset).join()
        {
            if styles
                .get(entity)
                .is_some_and(|style| !style.appearance.visibility.is_visible())
            {
                continue;
            }
            self.display_list.draw(entity, |surface| {
                let sets_color = vector_graphic.color.is_some()
                    || vector_graphic
                        .ops
                        .iter()
                        .any(|op| matches!(op, GraphicsOp::StrokeColor(_)));
                if sets_color {
                    surface.save();
                }
                if let Some(color) = vector_graphic.color {
                    surface.stroke_color(color);
                }
                for op in &vector_graphic.ops {
                    match op {
                        GraphicsOp::StrokeColor(color) => surface.stroke_color(*color),
                        GraphicsOp::Line {
                            from_x,
                            from_y,
                            to_x,
                            to_y,
                            thickness,
                        } => {
                            surface.line_string(
                                vec![
                                    Point {
                                        x: *from_x,
                                        y: *from_y,
                                    },
                                    Point { x: *to_x, y: *to_y },
                                ],
                                *thickness,
                            );
                        }
                    }
                }
                if sets_color {
                    surface.restore();
                }
            });
        }
    }
}

pub struct ContentRectCalculator {
    pub bitset: specs::BitSet,
    pub content_rect: Option<Rect>,
}

impl<'a> System<'a> for ContentRectCalculator {
    type SystemData = (ReadStorage<'a, Position>,);

    fn run(&mut self, (positions,): Self::SystemData) {
        for (
            &Position {
                x,
                y,
                width,
                height,
                ..
            },
            ..,
        ) in (&positions, &self.bitset).join()
        {
            if width == PixelLength(0.0) || height == PixelLength(0.0) {
                continue;
            }
            if let Some(r) = self.content_rect {
                self.content_rect = Some(r.union(Rect {
                    x,
                    y,
                    width,
                    height,
                }))
            } else {
                self.content_rect = Some(Rect {
                    x,
                    y,
                    width,
                    height,
                })
            }
        }
    }
}

/// Compare fragment claims with the paintables that actually emitted commands. Multiple
/// operations from one paintable (or a paragraph plus its color glyphs) count as one.
fn audit_fragment_coverage(
    world: &specs::World,
    page: usize,
    list: &DisplayList,
    background_end: usize,
    passes: [(usize, PaintKind); 5],
) {
    let Some(tree) = world.try_fetch::<crate::layout::fragments::FragmentTree>() else {
        return;
    };
    let mut start = background_end;
    let mut seen = rustc_hash::FxHashSet::default();
    let mut missing = 0;
    let mut duplicates = 0;
    for (end, kind) in passes {
        for element in &list.items[start..end] {
            if !seen.insert((kind, element.entity)) {
                continue;
            }
            match tree.claims(page, kind, element.entity) {
                1 => {}
                count => {
                    missing += usize::from(count == 0);
                    duplicates += usize::from(count > 1);
                    log::debug!(target: "umbruch::paint_coverage",
                        "page {page}: {kind:?} entity {} has {count} fragment claims",
                        element.entity.id(),
                    );
                }
            }
        }
        start = end;
    }
    log::debug!(target: "umbruch::paint_coverage",
        "page {page}: {} emitted paintables, {missing} missing, {duplicates} duplicated",
        seen.len(),
    );
}

pub fn generate_display_list(world: &mut specs::World) -> PrintPages {
    let mut printed = generate_unprepared_display_list(world);
    let mut island_scenes = vec![None; printed.islands.len()];
    let mut raster_images = svg_paths::RasterImages::new();
    for (index, island) in printed.islands.iter_mut().enumerate().rev() {
        island.display_list.prepare_images(
            &island_scenes,
            &mut printed.font_map,
            &mut raster_images,
        );
        island_scenes[index] = Some(std::sync::Arc::new(Subscene {
            width: island.width,
            height: island.height,
            drawing: island.display_list.clone(),
        }));
    }
    for page in &mut printed.pages {
        page.display_list
            .prepare_images(&island_scenes, &mut printed.font_map, &mut raster_images);
    }
    printed
}

/// Collects commands before SVGs are resolved against the complete set of HTML islands.
pub(crate) fn generate_unprepared_display_list(world: &mut specs::World) -> PrintPages {
    <DisplayText as System>::SystemData::setup(world);
    <DisplayVectorGraphics as System>::SystemData::setup(world);
    <DisplayImages as System>::SystemData::setup(world);

    let pages = world.read_resource::<Option<Pages>>();
    let pages = pages.as_ref().unwrap();
    let mut page_vec = vec![];

    // The background of the canvas is the background of the root element, or of the body if the
    // root element has none. It is painted over every page, on top of the background of the
    // page.
    // https://www.w3.org/TR/css-backgrounds-3/#special-backgrounds
    let canvas = *world.read_resource::<crate::layout::components::CanvasEntities>();
    let has_background = |style: &ComputedValues| {
        crate::style::properties::color::color_to_paint(style.background.background_color)
            != PaintColor::transparent()
            || style
                .background
                .background_image
                .iter()
                .any(|image| !matches!(image, Image::None))
    };
    let canvas_source = {
        let styles = world.read_storage::<ComputedValues>();
        [canvas.html, canvas.body]
            .into_iter()
            .flatten()
            .find(|&entity| styles.get(entity).is_some_and(has_background))
    };
    let page_contexts = world.read_resource::<crate::layout::pages::Pages>();
    let page_styles = world.read_resource::<crate::layout::pages::PageStyles>();
    let background_entity = world.entities().create();

    let paint_plan = crate::layout::stacking::compile(world);
    let empty_plan = crate::layout::paint_events::PagePlan::default();

    for (page_index, page) in pages.iter().enumerate() {
        let mut display_list = DisplayList::default();
        // (a page that has no size has nothing to paint)
        if page.size.0.to_px() > 0.0 && page.size.1.to_px() > 0.0 {
            let rect = Rect {
                x: PixelLength(0.0),
                y: PixelLength(0.0),
                width: page.size.0,
                height: page.size.1,
            };
            if let Some(style) = page_contexts
                .0
                .get(page_index)
                .and_then(|c| page_styles.style(c))
            {
                display_list.page_background(style, rect, background_entity);
            }
            if let Some(source) = canvas_source {
                let styles = world.read_storage::<ComputedValues>();
                if let Some(style) = styles.get(source) {
                    display_list.page_background(style, rect, background_entity);
                }
            }
        }
        let background_end = display_list.items.len();
        let mut bitset = specs::BitSet::new();
        page.add_elements_to_set(&mut bitset);

        let mut decorations_builder = DisplayDecoration {
            display_list,
            bitset,
            canvas_source,
            collapsed_borders: false,
        };
        decorations_builder.run_now(world);

        let display_list = decorations_builder.display_list;
        let decoration_end = display_list.items.len();
        let bitset = decorations_builder.bitset;

        let mut collapsed_builder = DisplayDecoration {
            display_list,
            bitset,
            canvas_source,
            collapsed_borders: true,
        };
        collapsed_builder.run_now(world);
        let display_list = collapsed_builder.display_list;
        let collapsed_end = display_list.items.len();
        let bitset = collapsed_builder.bitset;

        let mut graphics_builder = DisplayVectorGraphics {
            display_list,
            bitset,
        };
        graphics_builder.run_now(world);

        let graphics_end = graphics_builder.display_list.items.len();
        let mut image_builder = DisplayImages {
            display_list: graphics_builder.display_list,
            bitset: graphics_builder.bitset,
        };
        image_builder.run_now(world);

        let display_list = image_builder.display_list;
        let image_end = display_list.items.len();
        let bitset = image_builder.bitset;

        let mut text_builder = DisplayText {
            display_list,
            bitset,
        };
        text_builder.run_now(world);
        let display_list = text_builder.display_list;
        let drawing = {
            let scopes = world.read_resource::<crate::layout::components::TransformScopes>();
            let positions = world.read_storage::<Position>();
            let page_rect = Rect {
                x: PixelLength(0.0),
                y: PixelLength(0.0),
                width: page.size.0,
                height: page.size.1,
            };
            let passes = [
                (decoration_end, PaintKind::Decoration),
                (collapsed_end, PaintKind::CollapsedBorders),
                (graphics_end, PaintKind::VectorGraphics),
                (image_end, PaintKind::Image),
                (display_list.items.len(), PaintKind::Paragraph),
            ];
            if log::log_enabled!(target: "umbruch::paint_coverage", log::Level::Debug) {
                audit_fragment_coverage(world, page_index, &display_list, background_end, passes);
            }
            display_list.finish(
                paint_plan.get(page_index).unwrap_or(&empty_plan),
                background_end,
                passes,
                &scopes,
                &positions,
                page_index,
                page_rect,
            )
        };

        let bitset = text_builder.bitset;

        let mut content_rect_calculator = ContentRectCalculator {
            bitset,
            content_rect: None,
        };
        content_rect_calculator.run_now(world);
        let content_rect = content_rect_calculator.content_rect.unwrap_or_default();

        page_vec.push(PrintPage {
            display_list: drawing,
            width: page.size.0,
            height: page.size.1,
            content_rect,
        });
    }

    let islands = if world.has_value::<IslandPages>() {
        std::mem::take(&mut world.write_resource::<IslandPages>().0)
    } else {
        vec![]
    };
    PrintPages {
        islands,
        font_map: (*world.read_resource::<crate::layout::FontMap>()).clone(),
        pages: page_vec,
        hyperlinks: world.read_resource::<Hyperlinks>().0.clone(),
        named_destinations: world
            .try_fetch::<crate::layout::components::NamedDestinations>()
            .map(|destinations| destinations.0.clone())
            .unwrap_or_default(),
        page_labels: world
            .try_fetch::<crate::layout::margin_boxes::PageLabels>()
            .map(|labels| labels.0.clone())
            .unwrap_or_default(),
        outline: world
            .try_fetch::<crate::layout::components::Outline>()
            .map(|outline| outline.0.clone())
            .unwrap_or_default(),
        structure: world
            .read_resource::<crate::tagging::StructureTree>()
            .deref()
            .clone(),
    }
}
