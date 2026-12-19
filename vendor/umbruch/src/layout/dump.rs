//! Serializes the computed layout as JSON so it can be inspected or compared against the layout
//! of other engines.
//!
//! `document` is a tree that mirrors the DOM. Every node that has a layout box carries its
//! `border` box (like `getBoundingClientRect()`), its `content` box and the `padding`, `border`
//! and `margin` widths. All lengths are in CSS pixels, with the origin at the top left corner of
//! the page the box was placed on.
//!
//! `paint` lists what ends up on the page independent of the document structure, which is what a
//! reftest compares: the filled `rects` (backgrounds and borders) and the `text` paragraphs with
//! their glyph runs, and the stroked `lines`. `css_paint_plan` shows the order in which each page
//! is painted (what the fragment compiler makes of the fragment tree).
//!
//! `fragment_tree` records page-local occurrences and their placement relationships. Box source
//! and containing block are separate fields. It is independent of the current paint plan.

use std::fmt::Write;

use specs::{Join, World, WorldExt};

use crate::layout::components::{
    Decoration, DecorationFragment, EdgeValues, Fragmented, KernedGlyph, KernedItem, LayoutEntity,
    NO_CLUSTER, Paragraph, Position, TextOperator, TextRun,
};
use crate::layout::construct::AssignLayoutEntity;
use crate::parser::ParsedData;
use crate::style::properties::computed::{IccSpace, PaintColor, PixelLength};
use crate::tree::{DomRef, TreeLinked};

pub fn dump_layout(dom: &DomRef, world: &World) -> String {
    let mut out = String::from("{\n\"document\": ");
    dump_node(dom, world, 0, &mut out);
    out.push_str(",\n\"paint\": {\n\"rects\": [");
    let mut rects = Vec::new();
    collect_rects(dom, world, &mut rects);
    collect_fragment_rects(world, &mut rects);
    if let Some(margins) = world.try_fetch::<super::components::PaintMarginBoxes>() {
        for entity in margins.0.iter().filter_map(|margin| margin.decoration) {
            push_rects(entity, world, &mut rects);
        }
    }
    out.push_str(&rects.join(",\n"));
    out.push_str("],\n\"text\": [");
    out.push_str(&dump_paragraphs(world).join(",\n"));
    out.push_str("],\n\"lines\": [");
    out.push_str(&dump_lines(world).join(",\n"));
    out.push_str("]\n}");
    let pages: Vec<_> = super::stacking::compile(world)
        .into_iter()
        .map(dump_plan_page)
        .collect();
    out.push_str(",\n\"css_paint_plan\": ");
    out.push_str(&serde_json::json!({"pages": pages}).to_string());
    if let Some(tree) = world.try_fetch::<super::fragments::FragmentTree>() {
        out.push_str(",\n\"fragment_tree\": ");
        out.push_str(&tree.dump().to_string());
    }
    out.push_str("\n}\n");
    out
}

fn dump_plan_page(page: super::paint_events::PagePlan) -> serde_json::Value {
    use super::paint_events::PaintEntry::*;
    use serde_json::json;

    let entries: Vec<_> = page.entries.into_iter().map(|entry| {
        let (kind, entity) = match entry {
            PageBackground => return json!({"kind": "page_background"}),
            CanvasBackground => return json!({"kind": "canvas_background"}),
            Decoration { entity, owner } => {
                return json!({"kind": "decoration", "entity": entity.id(), "owner": owner.id()});
            }
            CollapsedBorders(entity) => ("collapsed_borders", entity),
            Image(entity) => ("image", entity),
            Paragraph(entity) => ("paragraph", entity),
            VectorGraphics(entity) => ("vector_graphics", entity),
            BeginScope(entity) => ("begin_scope", entity),
            EndScope(entity) => ("end_scope", entity),
        };
        json!({"kind": kind, "entity": entity.id()})
    }).collect();
    json!({"entries": entries})
}

fn dump_node(node: &DomRef, world: &World, depth: usize, out: &mut String) {
    let indent = "  ".repeat(depth);
    let entity = node.layout_entity().map(|LayoutEntity(e)| e);

    out.push_str(&indent);
    out.push('{');
    match &node.html_data {
        ParsedData::Element(element) => {
            let attributes = element.attributes.borrow();
            let attr = |name: &str| {
                attributes
                    .iter()
                    .find(|(qname, _)| &*qname.local == name)
                    .map(|(_, attr)| attr.value.to_string())
            };
            write!(
                out,
                "\"type\": \"element\", \"tag\": {}",
                json_string(&element.name.local)
            )
            .unwrap();
            if let Some(id) = attr("id") {
                write!(out, ", \"id\": {}", json_string(&id)).unwrap();
            }
            if let Some(class) = attr("class") {
                write!(out, ", \"class\": {}", json_string(&class)).unwrap();
            }
        }
        ParsedData::Text(_) => out.push_str("\"type\": \"text\""),
        ParsedData::Document(_) => out.push_str("\"type\": \"document\""),
        _ => {
            out.push_str("\"type\": \"other\"}");
            return;
        }
    }

    if let Some(entity) = entity {
        if let Some(text_run) = world.read_storage::<TextRun>().get(entity) {
            write!(out, ", \"text\": {}", json_string(&text_run.text)).unwrap();
        }
        // the text of the marker of a list item, which is drawn outside of the item
        if let Some(marker) = world
            .read_storage::<super::components::ListMarker>()
            .get(entity)
        {
            write!(out, ", \"marker\": {}", json_string(&marker.text)).unwrap();
        }
        if let Some(pos) = world.read_storage::<Position>().get(entity).copied() {
            let deco = world
                .read_storage::<Decoration>()
                .get(entity)
                .copied()
                .unwrap_or_default();
            write_boxes(out, pos, deco);
        }
    }

    let children: Vec<DomRef> = TreeLinked::children(node).collect();
    if children.is_empty() {
        out.push('}');
    } else {
        out.push_str(", \"children\": [\n");
        for (i, child) in children.iter().enumerate() {
            if i > 0 {
                out.push_str(",\n");
            }
            dump_node(child, world, depth + 1, out);
        }
        write!(out, "\n{}]}}", indent).unwrap();
    }
}

fn write_boxes(out: &mut String, pos: Position, deco: Decoration) {
    let (pad, bor) = (deco.padding, deco.border);
    let border_box = Rect {
        x: pos.x.to_px() - pad.left.to_px() - bor.left.to_px(),
        y: pos.y.to_px() - pad.top.to_px() - bor.top.to_px(),
        width: pos.width.to_px()
            + pad.left.to_px()
            + pad.right.to_px()
            + bor.left.to_px()
            + bor.right.to_px(),
        height: pos.height.to_px()
            + pad.top.to_px()
            + pad.bottom.to_px()
            + bor.top.to_px()
            + bor.bottom.to_px(),
    };
    let content = Rect {
        x: pos.x.to_px(),
        y: pos.y.to_px(),
        width: pos.width.to_px(),
        height: pos.height.to_px(),
    };
    write!(out, ", \"page\": {}", pos.page).unwrap();
    write!(out, ", \"border_box\": {}", border_box).unwrap();
    write!(out, ", \"content_box\": {}", content).unwrap();
    write!(out, ", \"padding\": {}", Edges(pad)).unwrap();
    write!(out, ", \"border\": {}", Edges(bor)).unwrap();
    write!(out, ", \"margin\": {}", Edges(deco.margin)).unwrap();
    if deco.background_color.alpha() > 0 {
        write!(out, ", \"background\": {}", color(deco.background_color)).unwrap();
    }
}

fn color(c: PaintColor) -> String {
    match c {
        PaintColor::Srgb(c) => format!("[{}, {}, {}, {}]", c.red, c.green, c.blue, c.alpha),
        // the colours of another space: the encoded components of an ICC space or CIE XYZ (D65), and alpha
        PaintColor::Icc(c) => {
            let [r, g, b] = c.components();
            let name = match c.space {
                IccSpace::SrgbLinear => "srgb-linear",
                IccSpace::DisplayP3 => "display-p3",
                IccSpace::DisplayP3Linear => "display-p3-linear",
                IccSpace::A98Rgb => "a98-rgb",
                IccSpace::ProphotoRgb => "prophoto-rgb",
                IccSpace::Rec2020 => "rec2020",
            };
            format!(
                "[\"{name}\", {}, {}, {}, {}]",
                number(r),
                number(g),
                number(b),
                c.alpha
            )
        }
        PaintColor::Xyz(c) => {
            let [x, y, z] = c.components();
            format!(
                "[\"xyz\", {}, {}, {}, {}]",
                number(x),
                number(y),
                number(z),
                c.alpha
            )
        }
    }
}

/// Collects the rectangles that are filled with a solid color for the element tree below `node`.
/// Boxes that are split across pages are painted by their fragments, which are collected
/// separately.
fn collect_rects(node: &DomRef, world: &World, rects: &mut Vec<String>) {
    let entity = node.layout_entity().map(|LayoutEntity(e)| e);
    if let (ParsedData::Element(_), Some(entity)) = (&node.html_data, entity) {
        if world.read_storage::<Fragmented>().get(entity).is_none() {
            push_rects(entity, world, rects);
        }
    }
    for child in TreeLinked::children(node) {
        collect_rects(&child, world, rects);
    }
}

fn collect_fragment_rects(world: &World, rects: &mut Vec<String>) {
    let entities = world.entities();
    let fragments = world.read_storage::<DecorationFragment>();
    for (entity, _) in (&entities, &fragments).join() {
        push_rects(entity, world, rects);
    }
    // the rules between the columns
    let column_rules = world.read_storage::<crate::layout::components::ColumnRule>();
    for (entity, _) in (&entities, &column_rules).join() {
        push_rects(entity, world, rects);
    }
    let footnote_areas = world.read_storage::<crate::layout::components::FootnoteAreaBox>();
    for (entity, _) in (&entities, &footnote_areas).join() {
        push_rects(entity, world, rects);
    }
}

fn push_rects(entity: specs::Entity, world: &World, rects: &mut Vec<String>) {
    if let Some(pos) = world.read_storage::<Position>().get(entity).copied() {
        let deco = world
            .read_storage::<Decoration>()
            .get(entity)
            .copied()
            .unwrap_or_default();
        let (pad, bor) = (deco.padding, deco.border);
        let (x, y) = (
            pos.x.to_px() - pad.left.to_px() - bor.left.to_px(),
            pos.y.to_px() - pad.top.to_px() - bor.top.to_px(),
        );
        let width = pos.width.to_px()
            + pad.left.to_px()
            + pad.right.to_px()
            + bor.left.to_px()
            + bor.right.to_px();
        let height = pos.height.to_px()
            + pad.top.to_px()
            + pad.bottom.to_px()
            + bor.top.to_px()
            + bor.bottom.to_px();
        let mut push = |c: PaintColor, x: f32, y: f32, width: f32, height: f32| {
            if c.alpha() > 0 && width > 0.0 && height > 0.0 {
                rects.push(format!(
                    "{{\"page\": {}, \"x\": {}, \"y\": {}, \"width\": {}, \"height\": {}, \"color\": {}}}",
                    pos.page, number(x), number(y), number(width), number(height), color(c)
                ));
            }
        };
        // the background is painted below the borders
        push(deco.background_color, x, y, width, height);
        // an image of one opaque colour is painted like a box of that colour
        if let Some(image) = world
            .read_storage::<crate::layout::components::ImageBox>()
            .get(entity)
        {
            if let crate::image::LoadedImage::Raster(raster) = &*image.image {
                if let Some([red, green, blue]) = raster.uniform_color() {
                    push(
                        PaintColor::srgb(red, green, blue, 255),
                        pos.x.to_px(),
                        pos.y.to_px(),
                        pos.width.to_px(),
                        pos.height.to_px(),
                    );
                }
            }
        }
        if let Some(edges) = deco.collapsed {
            // the borders of a table with collapsing borders are centered on the edges of the
            // border box (see `DisplayDecoration`)
            let lines = [
                (edges.top, true, y),
                (edges.bottom, true, y + height),
                (edges.left, false, x),
                (edges.right, false, x + width),
            ];
            for (edge, horizontal, at) in lines {
                if !edge.paint {
                    continue;
                }
                let (w, start, end) = (
                    edge.width.to_px(),
                    edge.extend_start.to_px(),
                    edge.extend_end.to_px(),
                );
                if horizontal {
                    push(edge.color, x - start, at - w / 2.0, width + start + end, w);
                } else {
                    push(edge.color, at - w / 2.0, y - start, w, height + start + end);
                }
            }
            return;
        }
        let bc = deco.border_color;
        push(bc.top, x, y, width, bor.top.to_px());
        push(
            bc.bottom,
            x,
            y + height - bor.bottom.to_px(),
            width,
            bor.bottom.to_px(),
        );
        push(bc.left, x, y, bor.left.to_px(), height);
        push(
            bc.right,
            x + width - bor.right.to_px(),
            y,
            bor.right.to_px(),
            height,
        );
    }
}

fn dump_paragraphs(world: &World) -> Vec<String> {
    let positions = world.read_storage::<Position>();
    let paragraphs = world.read_storage::<Paragraph>();
    let mut out = Vec::new();
    for (pos, paragraph) in (&positions, &paragraphs).join() {
        let ops: Vec<String> = paragraph
            .ops
            .iter()
            .map(|op| op_json(op, &paragraph.ops.glyphs))
            .collect();
        // the text that the glyphs were shaped from, with the cluster of every glyph
        let pieces: Vec<String> = paragraph
            .ops
            .pieces
            .iter()
            .map(|piece| {
                let clusters: Vec<String> = paragraph.ops.glyphs
                    [piece.glyphs.start as usize..piece.glyphs.end as usize]
                    .iter()
                    .map(|glyph| match glyph.cluster {
                        NO_CLUSTER => "null".to_string(),
                        cluster => cluster.to_string(),
                    })
                    .collect();
                format!(
                    "{{\"text\": {}, \"rtl\": {}, \"glyphs\": [{}, {}], \"clusters\": [{}]}}",
                    json_string(paragraph.ops.piece_text(piece)),
                    piece.rtl,
                    piece.glyphs.start,
                    piece.glyphs.end,
                    clusters.join(", ")
                )
            })
            .collect();
        out.push(format!(
            "{{\"page\": {}, \"x\": {}, \"y\": {}, \"ops\": [{}], \"pieces\": [{}]}}",
            pos.page,
            number(paragraph.start_pos.0.to_px()),
            number(paragraph.start_pos.1.to_px()),
            ops.join(", "),
            pieces.join(", ")
        ));
    }
    out
}

/// The straight lines that are stroked, such as text decorations and fraction bars.
fn dump_lines(world: &World) -> Vec<String> {
    use crate::layout::components::{GraphicsOp, VectorGraphics};
    let positions = world.read_storage::<Position>();
    let graphics = world.read_storage::<VectorGraphics>();
    let mut out = Vec::new();
    for (pos, graphic) in (&positions, &graphics).join() {
        let mut stroke = graphic.color;
        for op in &graphic.ops {
            if let GraphicsOp::StrokeColor(color) = op {
                stroke = Some(*color);
                continue;
            }
            let GraphicsOp::Line {
                from_x,
                from_y,
                to_x,
                to_y,
                thickness,
            } = op
            else {
                continue;
            };
            out.push(format!(
                "{{\"page\": {}, \"from\": [{}, {}], \"to\": [{}, {}], \"thickness\": {}, \"color\": {}}}",
                pos.page,
                number(from_x.to_px()),
                number(from_y.to_px()),
                number(to_x.to_px()),
                number(to_y.to_px()),
                number(thickness.to_px()),
                stroke.map_or("null".to_string(), color),
            ));
        }
    }
    out
}

fn glyph_ids(glyphs: &[KernedGlyph]) -> String {
    let ids: Vec<String> = glyphs.iter().map(|g| g.glyph.0.to_string()).collect();
    format!("[{}]", ids.join(", "))
}

fn op_json(op: &TextOperator, glyphs: &[KernedGlyph]) -> String {
    match op {
        TextOperator::SetFont(name, size) => {
            format!(
                "{{\"op\": \"font\", \"name\": {}, \"size\": {}}}",
                json_string(name),
                number(size.to_px())
            )
        }
        TextOperator::SetColor(c) => format!("{{\"op\": \"color\", \"value\": {}}}", color(*c)),
        TextOperator::KernedGlyphs(range) => {
            let mut items: Vec<String> = Vec::new();
            range.for_each_item(glyphs, |item| {
                items.push(match item {
                    KernedItem::Glyphs(run) => glyph_ids(run),
                    KernedItem::Kern(kern) => number(kern.0 as f32),
                })
            });
            format!("{{\"op\": \"kerned\", \"items\": [{}]}}", items.join(", "))
        }
        TextOperator::SetWordSpacing(spacing) => {
            format!(
                "{{\"op\": \"word_spacing\", \"value\": {}}}",
                number(spacing.to_px())
            )
        }
        TextOperator::BeginActualText(text) => {
            format!(
                "{{\"op\": \"actual_text\", \"text\": {}}}",
                json_string(text)
            )
        }
        TextOperator::ColorGlyph { glyph, .. } => {
            format!("{{\"op\": \"color_glyph\", \"glyph\": {}}}", glyph.0)
        }
        TextOperator::BeginArtifact => "{\"op\": \"artifact\"}".to_string(),
        TextOperator::BeginTag(tag) => format!(
            "{{\"op\": \"tag\", \"node\": {}, \"slot\": {}, \"offset\": {}}}",
            tag.node, tag.slot, tag.offset
        ),
        TextOperator::EndMarkedContent => "{\"op\": \"end_marked_content\"}".to_string(),
        TextOperator::SetRise(rise) => {
            format!("{{\"op\": \"rise\", \"value\": {}}}", number(rise.to_px()))
        }
        TextOperator::SetTransform(m) => format!(
            "{{\"op\": \"transform\", \"matrix\": [{}, {}, {}, {}, {}, {}]}}",
            number(m.a),
            number(m.b),
            number(m.c),
            number(m.d),
            number(m.e.to_px()),
            number(m.f.to_px())
        ),
        TextOperator::NewLine { x_offset, leading } => format!(
            "{{\"op\": \"newline\", \"x_offset\": {}, \"leading\": {}}}",
            number(x_offset.to_px()),
            number(leading.to_px())
        ),
        TextOperator::Embed { x, y, .. } => format!(
            "{{\"op\": \"embed\", \"x\": {}, \"y\": {}}}",
            number(x.to_px()),
            number(y.to_px())
        ),
    }
}

struct Rect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl std::fmt::Display for Rect {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{{\"x\": {}, \"y\": {}, \"width\": {}, \"height\": {}}}",
            number(self.x),
            number(self.y),
            number(self.width),
            number(self.height)
        )
    }
}

struct Edges(EdgeValues<PixelLength>);

impl std::fmt::Display for Edges {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{{\"top\": {}, \"right\": {}, \"bottom\": {}, \"left\": {}}}",
            number(self.0.top.to_px()),
            number(self.0.right.to_px()),
            number(self.0.bottom.to_px()),
            number(self.0.left.to_px())
        )
    }
}

/// Formats a length rounded to 1/1000 px; JSON has no NaN or infinity so those become `null`.
fn number(value: f32) -> String {
    if !value.is_finite() {
        return "null".into();
    }
    let rounded = (value as f64 * 1000.0).round() / 1000.0;
    format!("{}", if rounded == 0.0 { 0.0 } else { rounded })
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_json_strings() {
        assert_eq!(json_string("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
    }

    #[test]
    fn numbers_are_rounded_and_finite() {
        assert_eq!(number(1.0), "1");
        assert_eq!(number(0.30000001), "0.3");
        assert_eq!(number(-0.0), "0");
        assert_eq!(number(f32::NAN), "null");
    }
}

/// The boxes of the elements with these `id`s, as the members `page`, `border_box`, `content_box`,
/// `padding`, `border` and `margin` that [`dump_layout`] writes for them. Returns the object of
/// every id that was found (the first element with that id, in document order, that has a box)
/// and the ids that were not.
pub fn element_boxes(
    dom: &DomRef,
    world: &World,
    ids: &[String],
) -> (serde_json::Map<String, serde_json::Value>, Vec<String>) {
    fn walk(
        node: &DomRef,
        world: &World,
        wanted: &std::collections::HashSet<&str>,
        found: &mut std::collections::HashMap<String, String>,
    ) {
        if let ParsedData::Element(element) = &node.html_data {
            let id = element
                .attributes
                .borrow()
                .iter()
                .find(|(qname, _)| &*qname.local == "id")
                .map(|(_, attr)| attr.value.to_string());
            if let (Some(id), Some(LayoutEntity(entity))) = (id, node.layout_entity()) {
                if wanted.contains(id.as_str()) && !found.contains_key(&id) {
                    if let Some(pos) = world.read_storage::<Position>().get(entity).copied() {
                        let deco = world
                            .read_storage::<Decoration>()
                            .get(entity)
                            .copied()
                            .unwrap_or_default();
                        let mut out = String::new();
                        write_boxes(&mut out, pos, deco);
                        // (members, each with a leading ", ")
                        found.insert(id, format!("{{{}}}", &out[2..]));
                    }
                }
            }
        }
        for child in TreeLinked::children(node) {
            walk(&child, world, wanted, found);
        }
    }
    let wanted: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut found = std::collections::HashMap::new();
    walk(dom, world, &wanted, &mut found);
    let mut boxes = serde_json::Map::new();
    let mut missing = Vec::new();
    for id in ids {
        match found
            .get(id)
            .and_then(|json| serde_json::from_str(json).ok())
        {
            Some(value) => {
                boxes.insert(id.clone(), value);
            }
            None => {
                if !missing.contains(id) {
                    missing.push(id.clone());
                }
            }
        }
    }
    (boxes, missing)
}
