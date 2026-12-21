//! MathML layout and painting with `formel`'s host API.
//!
//! The formula's elements are entities with a [`MathNode`] component (built in `construct.rs`).
//! [`EcsMathTree`] exposes them, together with their computed styles, as a
//! [`formel::host::MathTree`], so formel lays out umbruch's own tree with umbruch's CSS.

use super::{
    FontMap,
    components::{
        ContainingBlock, Decoration, GraphicsOp, ImageBox, IntrinsicSize, MathBox, MathNode,
        MathSegment, NO_CLUSTER, Paragraph, PieceKind, Position, TextOperator, TransformMatrix,
        VectorGraphics, ZIndex,
    },
    inline_size::calculate_padding_and_border,
    text::font::GlyphIndex,
};
use formel::{
    host::{
        Direction, Edges, FontFeatures, ForeignMetrics, Fragment, LineHeight, MathComputedStyle,
        MathElement, MathLayoutHost, MathShift, MathTree, NodeKind, NodeLayout, OperatorOverrides,
        Rect, TokenSegment, UaStyleHost, axis_height, default_operator_overrides, layout_math,
        resolve_ua_styles,
    },
    shaper::Shaper,
};
use specs::{Entities, Entity, Join, Read, ReadStorage, System, WriteStorage};

use crate::style::properties::computed::{
    self, ComputedValues, Display, MathStyle, PixelLength, color_to_paint,
};
use crate::style::properties::specified::{AutoBool, Direction as CssDirection};
use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use PixelLength as Px;

/// umbruch's ECS world, seen as a math tree.
struct EcsMathTree<'a, 'world> {
    root: Entity,
    nodes: &'a ReadStorage<'world, MathNode>,
    styles: &'a ReadStorage<'world, ComputedValues>,
    images: &'a ReadStorage<'world, ImageBox>,
    layouts: HashMap<Entity, NodeLayout>,
    cell_padding: HashMap<Entity, Edges<f32>>,
    /// One shaper per font face, by font name.
    fonts: Rc<HashMap<crate::layout::text::font::FontName, Rc<Shaper>>>,
}

impl<'a, 'world> EcsMathTree<'a, 'world> {
    fn new(
        root: Entity,
        nodes: &'a ReadStorage<'world, MathNode>,
        styles: &'a ReadStorage<'world, ComputedValues>,
        images: &'a ReadStorage<'world, ImageBox>,
        fonts: Rc<HashMap<crate::layout::text::font::FontName, Rc<Shaper>>>,
    ) -> Self {
        let mut tree = EcsMathTree {
            root,
            nodes,
            styles,
            images,
            layouts: HashMap::new(),
            cell_padding: HashMap::new(),
            fonts,
        };
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            if tree.kind(node) == NodeKind::Math(MathElement::Mtd) {
                let mut defaults = CellPadding {
                    styles,
                    values: HashMap::new(),
                };
                // Use the same padding resolver as standalone Formel. CSS still supplies the
                // font sizes and can override any side of a cell's padding.
                resolve_ua_styles(
                    &tree,
                    root,
                    &tree.font(root),
                    &MathComputedStyle::default(),
                    &mut defaults,
                );
                tree.cell_padding = defaults.values;
                break;
            }
            pending.extend(tree.children(node));
        }
        tree
    }

    fn node(&self, entity: Entity) -> &'a MathNode {
        self.nodes
            .get(entity)
            .expect("math element without a MathNode")
    }
}

struct CellPadding<'a, 'world> {
    styles: &'a ReadStorage<'world, ComputedValues>,
    values: HashMap<Entity, Edges<f32>>,
}

impl UaStyleHost<Entity> for CellPadding<'_, '_> {
    fn adjust_font_size(
        &mut self,
        node: Entity,
        _parent: &MathComputedStyle,
        _math_size: f32,
        style: &mut MathComputedStyle,
    ) {
        style.font_size = self.styles.get(node).unwrap().sizing.font_size.to_px();
    }

    fn set_style(&mut self, node: Entity, style: MathComputedStyle, _text: Option<String>) {
        if style.padding != Edges::default() {
            let position = &self.styles.get(node).unwrap().position;
            let padding = Edges {
                top: position.padding_top.for_math(style.padding.top),
                right: position.padding_right.for_math(style.padding.right),
                bottom: position.padding_bottom.for_math(style.padding.bottom),
                left: position.padding_left.for_math(style.padding.left),
            };
            self.values.insert(node, padding);
        }
    }
}

impl<'a> MathTree for EcsMathTree<'a, '_> {
    type NodeId = Entity;
    type Font = Rc<Shaper>;

    fn kind(&self, node: Entity) -> NodeKind {
        self.node(node).kind
    }

    fn children(&self, node: Entity) -> impl Iterator<Item = Entity> {
        self.node(node).children.iter().copied()
    }

    fn child_count(&self, node: Entity) -> usize {
        self.node(node).children.len()
    }

    fn style(&self, node: Entity) -> MathComputedStyle {
        let style = self
            .styles
            .get(node)
            .expect("math element without a computed style");
        let mut math_style = math_computed_style(style, self.node(node).dotless);
        if let Some(&padding) = self.cell_padding.get(&node) {
            math_style.padding = padding;
        }
        if node == self.root && style.box_.display != Display::Inline {
            // Block and atomic inline boxes get their outer edges from CSS layout.
            math_style.padding = Edges::default();
            math_style.border = Edges::default();
            math_style.margin = Edges::default();
        }
        math_style
    }

    fn font(&self, node: Entity) -> Self::Font {
        self.fonts[&self.node(node).font_name].clone()
    }

    fn text(&self, node: Entity) -> Option<Cow<'_, str>> {
        self.node(node).text.as_deref().map(Cow::Borrowed)
    }

    fn token_content(&self, node: Entity) -> Option<Vec<TokenSegment<Entity>>> {
        let segments = self.node(node).segments.as_ref()?;
        Some(
            segments
                .iter()
                .map(|segment| match segment {
                    MathSegment::Text(text) => TokenSegment::Text(text.clone()),
                    MathSegment::Foreign(entity) => TokenSegment::Foreign(*entity),
                })
                .collect(),
        )
    }

    fn attribute(&self, node: Entity, name: &str) -> Option<Cow<'_, str>> {
        if let Some(value) = self.node(node).attributes.get(name) {
            return Some(Cow::Borrowed(value.as_str()));
        }
        if name == "columnalign" && self.node(node).kind == NodeKind::Math(MathElement::Mtd) {
            return self.cell_alignment_from_css(node).map(Cow::Borrowed);
        }
        None
    }

    fn operator_overrides(&self, node: Entity) -> OperatorOverrides {
        let mut overrides = default_operator_overrides(self, node);
        if let Some(style) = self.styles.get(node) {
            if let Some(form) = style.math.form.into() {
                overrides.form = Some(form);
            }
            match style.math.operator_is_stretchy {
                AutoBool::True => overrides.stretchy = Some(true),
                AutoBool::False => overrides.stretchy = Some(false),
                AutoBool::Auto => {}
            }
        }
        overrides
    }
}

fn build_math_fonts(
    nodes: &ReadStorage<'_, MathNode>,
    font_map: &FontMap,
) -> Rc<HashMap<crate::layout::text::font::FontName, Rc<Shaper>>> {
    let mut fonts = HashMap::new();
    for node in nodes.join() {
        fonts.entry(node.font_name.clone()).or_insert_with(|| {
            let font = &font_map[&node.font_name];
            Rc::new(
                Shaper::from_slice(font.data.as_slice(), font.index)
                    .expect("the math font has a MATH table"),
            )
        });
    }
    Rc::new(fonts)
}

impl EcsMathTree<'_, '_> {
    /// The alignment of a table cell that the style sheet asks for with `justify-items`, as the
    /// value of `columnalign`. MathML 3 and 4 align cells with `columnalign` only, but browsers
    /// have no such attribute: Chromium aligns the content of a cell with `justify-items`, and
    /// the converters that target browsers (math-core) write it. A `columnalign` attribute on
    /// the cell wins, and a cell without `justify-items` takes the `columnalign` of its row or
    /// table. (`justify-items` is not inherited, so a value on the cell is the author's.)
    fn cell_alignment_from_css(&self, node: Entity) -> Option<&'static str> {
        use crate::style::properties::specified::ItemAlignment;
        let style = self.styles.get(node)?;
        let rtl = style.text.direction == CssDirection::Rtl;
        let (start, end) = if rtl {
            ("right", "left")
        } else {
            ("left", "right")
        };
        match style.layout.justify_items {
            ItemAlignment::Start | ItemAlignment::FlexStart => Some(start),
            ItemAlignment::End | ItemAlignment::FlexEnd => Some(end),
            ItemAlignment::Center => Some("center"),
            ItemAlignment::Normal | ItemAlignment::Stretch | ItemAlignment::Baseline => None,
        }
    }

    /// The margin box of foreign content. Only replaced content is laid out: an image is as big
    /// as its `width` and `height` say, else as its intrinsic size (keeping the ratio when only
    /// one of them is given), and sits on the baseline with its bottom margin edge. Padding and
    /// border of the image are not taken into account. Anything else has no size. See below for
    /// `vertical-align`.
    fn foreign_metrics(&self, entity: Entity) -> ForeignMetrics {
        use computed::GenericSize;
        let (Some(image), Some(style)) = (self.images.get(entity), self.styles.get(entity)) else {
            return ForeignMetrics::default();
        };
        let (natural_width, natural_height) = (image.width, image.height);
        let ratio = if natural_height > 0.0 {
            natural_width / natural_height
        } else {
            0.0
        };
        let specified = |size: GenericSize| {
            (!matches!(size, GenericSize::Auto))
                .then(|| size.absolute(Px(0.0), Px(0.0)).max(Px::ZERO))
        };
        let (width, height) = match (
            specified(style.position.width),
            specified(style.position.height),
        ) {
            (Some(width), Some(height)) => (width, height),
            (Some(width), None) if ratio > 0.0 => (width, width / ratio),
            (None, Some(height)) => (height * ratio, height),
            _ => (Px(natural_width), Px(natural_height)),
        };
        let deco = calculate_padding_and_border(Px(0.0), style);
        let margin_left = style.margin.margin_left.absolute(Px::ZERO, Px::ZERO);
        let margin_right = style.margin.margin_right.absolute(Px::ZERO, Px::ZERO);
        // `vertical-align` raises the box: a length or a percentage of the `line-height` as in
        // CSS, `middle` puts its middle on the math axis (CSS puts it half an x-height above the
        // baseline; the axis is what a formula is centered on). The other values refer to a line
        // box, which a formula does not have: they are the baseline.
        let shift = match style.box_.vertical_align {
            computed::VerticalAlign::LengthPercentage(length) => {
                let line_height = match style.sizing.line_height {
                    computed::LineHeight::LengthPercentage(line_height) => {
                        line_height.absolute(style.sizing.font_size)
                    }
                    computed::LineHeight::Normal => style.sizing.font_size.scale_ratio(6, 5),
                };
                length.absolute(line_height)
            }
            computed::VerticalAlign::Middle => Px(axis_height(self, entity)) - height / 2,
            _ => Px::ZERO,
        };
        ForeignMetrics {
            width: (margin_left + width + margin_right).to_px(),
            ascent: (deco.margin.top + height + shift).to_px(),
            descent: (deco.margin.bottom - shift).to_px(),
        }
    }
}

impl MathLayoutHost for EcsMathTree<'_, '_> {
    fn layout_foreign(&mut self, node: Entity) -> ForeignMetrics {
        self.foreign_metrics(node)
    }

    fn set_layout(&mut self, node: Entity, layout: NodeLayout) {
        self.layouts.insert(node, layout);
    }
}

/// The style mlayout needs, from umbruch's computed values. Percentages of padding and margins
/// resolve against 0, as math elements have no definite containing block width.
fn math_computed_style(style: &ComputedValues, dotless: bool) -> MathComputedStyle {
    let deco = calculate_padding_and_border(Px(0.0), style);
    let edges = |e: &super::components::EdgeValues<Px>| Edges {
        top: e.top.to_px(),
        right: e.right.to_px(),
        bottom: e.bottom.to_px(),
        left: e.left.to_px(),
    };
    // formel keeps at most `FontFeatures::CAPACITY` settings; a later setting of a tag wins.
    let mut font_features = FontFeatures::new();
    if dotless {
        // Reserve a slot for dtls. An explicit setting (including zero) can override it.
        font_features.set(*b"dtls", 1);
    }
    for &(tag, value) in &style.font.font_feature_settings.0 {
        font_features.set(tag, value);
    }
    MathComputedStyle {
        font_size: style.sizing.font_size.to_px(),
        line_height: match style.sizing.line_height {
            computed::LineHeight::Normal => LineHeight::Normal,
            computed::LineHeight::LengthPercentage(computed::LengthPercentage::Percentage(
                factor,
            )) => LineHeight::Number(factor.0),
            computed::LineHeight::LengthPercentage(length) => {
                LineHeight::Length(length.absolute(style.sizing.font_size).to_px())
            }
        },
        font_features,
        math_depth: style.math.depth(),
        math_style: match style.math.math_style {
            MathStyle::Normal => formel::host::MathStyle::Normal,
            MathStyle::Compact => formel::host::MathStyle::Compact,
        },
        math_shift: match style.math.math_shift {
            computed::MathShift::Normal => MathShift::Normal,
            computed::MathShift::Compact => MathShift::Compact,
        },
        direction: match style.text.direction {
            CssDirection::Ltr => Direction::Ltr,
            CssDirection::Rtl => Direction::Rtl,
        },
        padding: edges(&deco.padding),
        border: edges(&deco.border),
        margin: Edges {
            top: deco.margin.top.to_px(),
            right: style.margin.margin_right.absolute(Px(0.0), Px(0.0)).to_px(),
            bottom: deco.margin.bottom.to_px(),
            left: style.margin.margin_left.absolute(Px(0.0), Px(0.0)).to_px(),
        },
    }
}

/// Convert Formel's border box to the content box used by Umbruch's painters.
pub(super) fn content_box(mut position: Position, decoration: &Decoration) -> Position {
    let padding = &decoration.padding;
    let border = &decoration.border;
    let left = padding.left + border.left;
    let top = padding.top + border.top;
    position.x += left;
    position.y += top;
    position.width = (position.width - left - padding.right - border.right).max(Px(0.0));
    position.height = (position.height - top - padding.bottom - border.bottom).max(Px(0.0));
    position
}

/// Lays out every `<math>` element. Sets the intrinsic size of the `<math>` box, and the
/// position (relative to the `<math>` box) and decoration of each element inside it.
pub struct MathFormat {}

impl<'world> System<'world> for MathFormat {
    type SystemData = (
        Read<'world, FontMap>,
        Entities<'world>,
        WriteStorage<'world, Position>,
        ReadStorage<'world, MathNode>,
        ReadStorage<'world, ComputedValues>,
        ReadStorage<'world, ImageBox>,
        WriteStorage<'world, IntrinsicSize>,
        WriteStorage<'world, MathBox>,
        WriteStorage<'world, ContainingBlock>,
        WriteStorage<'world, Decoration>,
    );
    fn run(
        &mut self,
        (
            font_map,
            entities,
            mut positions,
            math_nodes,
            computed_values,
            images,
            mut intrinsic_sizes,
            mut math_boxes,
            mut parents,
            mut decorations,
        ): Self::SystemData,
    ) {
        let roots: Vec<Entity> = (&entities, &math_nodes)
            .join()
            .filter(|(_, node)| node.kind == NodeKind::Math(formel::host::MathElement::Math))
            .map(|(entity, _)| entity)
            .collect();
        if roots.is_empty() {
            return;
        }

        let fonts = build_math_fonts(&math_nodes, &font_map);
        for root in roots {
            let mut host =
                EcsMathTree::new(root, &math_nodes, &computed_values, &images, fonts.clone());
            let root_layout = layout_math(&mut host, root);
            let root_style = computed_values.get(root).unwrap();
            let mut origin = (0.0, 0.0);
            if root_style.box_.display == Display::Inline {
                // Inline math reserves the full border box on the line. Its descendants are
                // positioned relative to the content box, like other CSS boxes.
                let decoration = calculate_padding_and_border(Px(0.0), root_style);
                origin = (
                    -(decoration.padding.left + decoration.border.left).to_px(),
                    -(decoration.padding.top + decoration.border.top).to_px(),
                );
                decorations.insert(root, decoration).unwrap();
            }

            intrinsic_sizes
                .insert(
                    root,
                    IntrinsicSize::SizeWithBaseline {
                        width: Px(root_layout.size.width),
                        height: Px(root_layout.size.height),
                        baseline: Px(root_layout.baseline),
                    },
                )
                .unwrap();

            // Walk the tree top-down to turn the parent-relative locations into offsets from
            // the `<math>` box.
            let mut nodes = Vec::with_capacity(host.layouts.len());
            let mut stack = vec![(root, 0.0f32, 0.0f32)];
            while let Some((entity, parent_x, parent_y)) = stack.pop() {
                let Some(layout) = host.layouts.remove(&entity) else {
                    // not laid out, e.g. the children of foreign content
                    continue;
                };
                let (x, y) = if entity == root {
                    origin
                } else {
                    (parent_x + layout.location.x, parent_y + layout.location.y)
                };

                let node = math_nodes.get(entity).unwrap();
                if entity != root {
                    let mut decoration =
                        calculate_padding_and_border(Px(0.0), computed_values.get(entity).unwrap());
                    let mut position = Position {
                        x: Px(x),
                        y: Px(y),
                        width: Px(layout.size.width),
                        height: Px(layout.size.height),
                        z: ZIndex(0),
                        page: 0,
                    };
                    if node.kind == NodeKind::Foreign {
                        // Formel clamps foreign ascent and descent to zero for layout.
                        // Keep the original box relative to the baseline when positioning it.
                        let metrics = host.foreign_metrics(entity);
                        position.y += Px(layout.baseline - metrics.ascent);
                        position.height = Px(metrics.ascent + metrics.descent);
                    } else {
                        if let Some(padding) = host.cell_padding.get(&entity) {
                            decoration.padding.top = Px(padding.top);
                            decoration.padding.right = Px(padding.right);
                            decoration.padding.bottom = Px(padding.bottom);
                            decoration.padding.left = Px(padding.left);
                        }
                        position = content_box(position, &decoration);
                    }
                    positions.insert(entity, position).unwrap();
                    parents
                        .insert(entity, ContainingBlock { entity: root })
                        .unwrap();
                    decorations.insert(entity, decoration).unwrap();
                }

                // reversed, so that the nodes come out in tree order
                let children: Vec<Entity> = node.child_entities().collect();
                for child in children.into_iter().rev() {
                    stack.push((child, x, y));
                }
                nodes.push((entity, Px(x), Px(y), layout));
            }

            math_boxes.insert(root, MathBox { nodes }).unwrap();
        }
    }
}

/// Paints the glyphs and rules of every laid out formula.
pub struct LayoutMathGlyphs {}

impl LayoutMathGlyphs {
    #[allow(clippy::too_many_arguments)]
    fn paint_node(
        para: &mut Paragraph,
        graphics: &mut VectorGraphics,
        node: &MathNode,
        style: Option<&ComputedValues>,
        x: Px,
        y: Px,
        layout: &NodeLayout,
    ) {
        // The generated radical sign is one character, even when the font draws it with
        // several glyphs. All of its glyphs belong to the same cluster.
        let is_radical = matches!(
            node.kind,
            NodeKind::Math(MathElement::Msqrt | MathElement::Mroot)
        );
        let text = if is_radical {
            Some("√")
        } else {
            node.text.as_deref()
        };
        let mut color_set = false;
        if layout
            .fragments
            .iter()
            .any(|fragment| !matches!(fragment, Fragment::Glyphs { .. }))
        {
            if let Some(style) = style {
                graphics.ops.push(GraphicsOp::StrokeColor(color_to_paint(
                    style.appearance.color,
                )));
            }
        }
        for fragment in &layout.fragments {
            match fragment {
                Fragment::Glyphs {
                    origin,
                    font_size,
                    glyphs,
                } => {
                    if !color_set {
                        if let Some(style) = style {
                            para.ops.push(TextOperator::SetColor(color_to_paint(
                                style.appearance.color,
                            )));
                        }
                        color_set = true;
                    }
                    para.ops.push(TextOperator::SetFont(
                        node.font_name.clone(),
                        Px(*font_size),
                    ));

                    let first_glyph = para.ops.glyphs.len();
                    for glyph in glyphs {
                        let transform = TransformMatrix::translation(
                            x + Px(origin.x + glyph.offset.x),
                            y + Px(origin.y + glyph.offset.y),
                        );
                        para.ops.push(TextOperator::SetTransform(transform));
                        let cluster = if is_radical {
                            0
                        } else if text.is_some() {
                            glyph.cluster
                        } else {
                            NO_CLUSTER
                        };
                        para.ops.push_glyph(GlyphIndex(glyph.glyph), cluster);
                    }
                    let glyphs = first_glyph..para.ops.glyphs.len();
                    para.ops
                        .push_piece(glyphs, text.unwrap_or(""), false, PieceKind::Formula);
                }
                Fragment::Rule(rect) => push_rule(graphics, x, y, rect),
                Fragment::Line {
                    start,
                    end,
                    thickness,
                } => graphics.ops.push(GraphicsOp::Line {
                    from_x: x + Px(start.x),
                    from_y: y + Px(start.y),
                    to_x: x + Px(end.x),
                    to_y: y + Px(end.y),
                    thickness: Px(*thickness),
                }),
                Fragment::DashedRule(rect) => {
                    // dashes three times as long as the line is thick
                    let thickness = rect.size.width.min(rect.size.height);
                    let horizontal = rect.size.width >= rect.size.height;
                    let length = rect.size.width.max(rect.size.height);
                    let dash = (3.0 * thickness).max(0.5);
                    let mut start = 0.0;
                    while start < length {
                        let end = (start + dash).min(length);
                        let piece = if horizontal {
                            Rect::new(rect.origin.x + start, rect.origin.y, end - start, thickness)
                        } else {
                            Rect::new(rect.origin.x, rect.origin.y + start, thickness, end - start)
                        };
                        push_rule(graphics, x, y, &piece);
                        start += 2.0 * dash;
                    }
                }
            }
        }
    }
}

/// Paints a filled rectangle (relative to `(x, y)`) as a line along its longer side.
fn push_rule(graphics: &mut VectorGraphics, x: Px, y: Px, rect: &Rect) {
    if rect.size.width >= rect.size.height {
        let center = rect.origin.y + rect.size.height / 2.0;
        graphics.ops.push(GraphicsOp::Line {
            from_x: x + Px(rect.origin.x),
            from_y: y + Px(center),
            to_x: x + Px(rect.right()),
            to_y: y + Px(center),
            thickness: Px(rect.size.height),
        });
    } else {
        let center = rect.origin.x + rect.size.width / 2.0;
        graphics.ops.push(GraphicsOp::Line {
            from_x: x + Px(center),
            from_y: y + Px(rect.origin.y),
            to_x: x + Px(center),
            to_y: y + Px(rect.bottom()),
            thickness: Px(rect.size.width),
        });
    }
}

impl<'world> System<'world> for LayoutMathGlyphs {
    type SystemData = (
        Entities<'world>,
        ReadStorage<'world, MathBox>,
        ReadStorage<'world, MathNode>,
        ReadStorage<'world, Position>,
        WriteStorage<'world, Paragraph>,
        WriteStorage<'world, VectorGraphics>,
        ReadStorage<'world, ComputedValues>,
        Read<'world, crate::tagging::StructureTree>,
    );
    fn run(
        &mut self,
        (
            entities,
            math_boxes,
            math_nodes,
            positions,
            mut paragraphs,
            mut vector_graphics,
            computed_values,
            structure,
        ): Self::SystemData,
    ) {
        for (entity, math_box, pos) in (&entities, &math_boxes, &positions).join() {
            let mut para = Paragraph::new(Px(0.0), Px(0.0));
            let mut vg = VectorGraphics {
                color: computed_values
                    .get(entity)
                    .map(|style| color_to_paint(style.appearance.color)),
                ..Default::default()
            };
            for (node_entity, x, y, layout) in &math_box.nodes {
                let Some(node) = math_nodes.get(*node_entity) else {
                    continue;
                };
                Self::paint_node(
                    &mut para,
                    &mut vg,
                    node,
                    computed_values.get(*node_entity),
                    pos.x + *x,
                    pos.y + *y,
                    layout,
                );
            }
            // the formula is tagged as a whole
            if let Some(tag) = structure.content_tag(entity, 0) {
                para.ops.insert(0, TextOperator::BeginTag(tag));
                para.ops.push(TextOperator::EndMarkedContent);
            }
            paragraphs.insert(entity, para).unwrap();
            vector_graphics.insert(entity, vg).unwrap();
        }
    }
}
