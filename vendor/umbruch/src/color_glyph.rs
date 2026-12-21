//! Read the COLR paint graph for the PDF and AnyRender emitters.

use read_fonts::model::glyph::color::{
    Brush, ColorStop as StopRecord, CompositeMode, Extend, PaintSink,
};
use read_fonts::model::glyph::outline::{DrawMemory, DrawOptions, PathSink};
use read_fonts::types::{BoundingBox, GlyphId, Matrix};

pub(crate) fn read(
    face: &read_fonts::model::Font,
    glyph: GlyphId,
    foreground: Rgba,
) -> Option<Vec<Node>> {
    let color_glyph = face.color_glyphs().get(glyph)?;
    let palette = face
        .palettes()
        .get(0)
        .map_or(&[][..], |palette| palette.colors());
    let mut collector = Collector::new(face, palette, foreground);
    color_glyph.paint(&mut collector).ok()?;
    collector.finish()
}

/// A path of the outline of a glyph, in font units.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Segment {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Curve(f32, f32, f32, f32, f32, f32),
    Close,
}

#[derive(Default)]
struct Outline(Vec<Segment>);

impl PathSink for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.push(Segment::Move(x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.push(Segment::Line(x, y));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.push(Segment::Quad(x1, y1, x, y));
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.push(Segment::Curve(x1, y1, x2, y2, x, y));
    }
    fn close(&mut self) {
        self.0.push(Segment::Close);
    }
}

/// A colour with straight components in `0..=1`.
pub(crate) type Rgba = [f32; 4];

#[derive(Debug, Clone)]
pub(crate) enum Fill {
    Solid(Rgba),
    Linear {
        from: (f32, f32),
        to: (f32, f32),
        stops: Vec<(f32, Rgba)>,
        extend: Extend,
    },
    Radial {
        start: (f32, f32, f32),
        end: (f32, f32, f32),
        stops: Vec<(f32, Rgba)>,
        extend: Extend,
    },
    Sweep {
        center: (f32, f32),
        start: f32,
        end: f32,
        stops: Vec<(f32, Rgba)>,
        extend: Extend,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum Node {
    /// Paints the clip.
    Fill(Fill),
    Clip(Vec<Segment>, Vec<Node>),
    ClipBox([f32; 4], Vec<Node>),
    Transform([f32; 6], Vec<Node>),
    Layer(CompositeMode, Vec<Node>),
}

enum Frame {
    Root,
    Clip(Vec<Segment>),
    ClipBox([f32; 4]),
    Transform([f32; 6]),
    Layer(CompositeMode),
}

/// Reads the paint graph into a tree.
struct Collector<'f> {
    face: &'f read_fonts::model::Font,
    /// The colours of the first palette of the font.
    palette: &'f [read_fonts::model::glyph::color::Color],
    /// The text colour, for the palette index 0xFFFF.
    foreground: Rgba,
    stack: Vec<(Frame, Vec<Node>)>,
}

impl<'f> Collector<'f> {
    fn new(
        face: &'f read_fonts::model::Font,
        palette: &'f [read_fonts::model::glyph::color::Color],
        foreground: Rgba,
    ) -> Self {
        Collector {
            face,
            palette,
            foreground,
            stack: vec![(Frame::Root, Vec::new())],
        }
    }

    fn finish(mut self) -> Option<Vec<Node>> {
        while self.stack.len() > 1 {
            self.pop();
        }
        let (_, nodes) = self.stack.pop()?;
        (!nodes.is_empty()).then_some(nodes)
    }

    fn push(&mut self, frame: Frame) {
        self.stack.push((frame, Vec::new()));
    }

    fn pop(&mut self) {
        if self.stack.len() <= 1 {
            return;
        }
        let (frame, children) = self.stack.pop().unwrap();
        let node = match frame {
            Frame::Root => return,
            Frame::Clip(path) => Node::Clip(path, children),
            Frame::ClipBox(rect) => Node::ClipBox(rect, children),
            Frame::Transform(matrix) => Node::Transform(matrix, children),
            Frame::Layer(mode) => Node::Layer(mode, children),
        };
        self.stack.last_mut().unwrap().1.push(node);
    }

    /// The colour of a palette entry (0xFFFF is the text colour) with `alpha` applied.
    fn color(&self, palette_index: u16, alpha: f32) -> Rgba {
        let [r, g, b, a] = if palette_index == 0xFFFF {
            self.foreground
        } else {
            match self.palette.get(usize::from(palette_index)) {
                Some(color) => [
                    f32::from(color.red) / 255.0,
                    f32::from(color.green) / 255.0,
                    f32::from(color.blue) / 255.0,
                    f32::from(color.alpha) / 255.0,
                ],
                // a missing entry is transparent, which paints nothing
                None => [0.0; 4],
            }
        };
        [r, g, b, a * alpha]
    }

    fn stops(&self, stops: &[StopRecord]) -> Vec<(f32, Rgba)> {
        stops
            .iter()
            .map(|stop| (stop.offset, self.color(stop.palette_index, stop.alpha)))
            .collect()
    }
}

impl PaintSink for Collector<'_> {
    fn push_transform(&mut self, t: Matrix<f32>) {
        self.push(Frame::Transform([t.xx, t.yx, t.xy, t.yy, t.dx, t.dy]));
    }

    fn pop_transform(&mut self) {
        self.pop();
    }

    fn push_clip_glyph(&mut self, glyph: GlyphId) {
        let mut outline = Outline::default();
        if let Some(glyph) = self.face.outline_glyphs().get(glyph) {
            // a glyph that cannot be drawn clips everything away, like one without an outline
            let _ = glyph.draw(&DrawOptions::new(), DrawMemory::Scratch, &mut outline);
        }
        self.push(Frame::Clip(outline.0));
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox<f32>) {
        self.push(Frame::ClipBox([
            clip_box.x_min,
            clip_box.y_min,
            clip_box.x_max,
            clip_box.y_max,
        ]));
    }

    fn pop_clip(&mut self) {
        self.pop();
    }

    fn fill(&mut self, brush: Brush<'_>) {
        let fill = match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => Fill::Solid(self.color(palette_index, alpha)),
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => Fill::Linear {
                from: (p0.x, p0.y),
                to: (p1.x, p1.y),
                stops: self.stops(color_stops),
                extend,
            },
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => Fill::Radial {
                start: (c0.x, c0.y, r0),
                end: (c1.x, c1.y, r1),
                stops: self.stops(color_stops),
                extend,
            },
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => {
                // read-fonts counts the angles clockwise, the glyph is painted with y up
                Fill::Sweep {
                    center: (c0.x, c0.y),
                    start: -start_angle,
                    end: -end_angle,
                    stops: self.stops(color_stops),
                    extend,
                }
            }
        };
        self.stack.last_mut().unwrap().1.push(Node::Fill(fill));
    }

    fn push_layer(&mut self, mode: CompositeMode) {
        self.push(Frame::Layer(mode));
    }

    fn pop_layer(&mut self) {
        self.pop();
    }
}
