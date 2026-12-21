//! The box tree as seen by Taffy.
//!
//! The tree holds layout state for the ECS box hierarchy. Taffy node IDs carry the entity's
//! index and generation. Taffy's low-level traits are implemented on [`UmbruchTree`], which also gives
//! the measure functions access to the inline formatting contexts.

use crate::style::properties::calc::Calc;
use rustc_hash::FxHashMap as HashMap;
use specs::{Entity, ReadStorage, WriteStorage};
use std::num::NonZeroU32;
use std::ops::{Index, IndexMut};
use std::{cell::Cell, rc::Rc};
use taffy::geometry::{Line, Point, Size};
use taffy::style::{AvailableSpace, Position};
use umbruch_paginate::BoxRef;

/// How far short of the width of its longest line a box may be (in pixels) and still not break it:
/// the widths that Taffy adds up for the tracks of a grid differ from the measured ones by
/// rounding errors.
const MAX_CONTENT_SLACK: f32 = 0.01;
use taffy::tree::{
    AxisStaticEdge, AxisStaticPosition, Baselines, Cache, Layout, LayoutInput, LayoutOutput,
    NodeId, OofCandidate, OofPositioningArea, RequestedAxis, RunMode, SizingMode,
};
use taffy::{
    BlockContext, CacheTree, LayoutBlockContainer, LayoutContainingBlock, LayoutFlexboxContainer,
    LayoutGridContainer, LayoutPartialTree, MaybeResolve, ResolveOrZero, TraversePartialTree,
    TraverseTree, compute_block_layout, compute_cached_layout, compute_flexbox_layout,
    compute_grid_layout, compute_hidden_layout, compute_leaf_layout, compute_oof_layout,
};

use crate::ecs_hierarchy::{Hierarchy, WriteHierarchy};
use crate::layout::absolute::shrink_to_fit;
use crate::layout::components::{ImageBox, IntrinsicSize, TableCellSpan, TableColumns, TextRun};
use crate::layout::inline::{InlineFormattingContext, InlineView};
use crate::style::properties::computed::{ComputedValues, PixelLength};

use super::replaced;
use super::style::{is_out_of_flow, taffy_style_in};
use super::table::{GridTracks, TableStructure};
use crate::layout::inline::LineShape;
use crate::layout::writing_mode::Flow;
use taffy::DetailedGridInfo;

/// What is inside of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Content {
    /// Block-level boxes: the in-flow children of the node.
    Blocks,
    /// Inline content: the box has an [`InlineFormattingContext`], which is measured and broken
    /// into lines as a whole.
    Inline,
    /// A box without children whose size is its [`IntrinsicSize`], if it has one.
    Replaced,
    /// A table, laid out as a grid of its cells (see [`super::table`]). The children of the node
    /// are the grid items.
    Table,
}

#[derive(Debug)]
pub(super) struct Node {
    pub entity: Entity,
    /// The style in the logical axes of the flow of the node (see `flow`): the one that the
    /// box is laid out with, as a container and as an item of a container of the same flow.
    pub style: taffy::Style,
    /// The flow of the content of the box: `writing-mode`.
    pub flow: Flow,
    /// Whether the flow of the box is vertical when the one of its parent is horizontal, or the
    /// other way round: an orthogonal flow. It is laid out on its own, with the available space
    /// of its parent turned around, and its parent sees it with `item_style`.
    pub orthogonal: bool,
    /// The style of an orthogonal flow in the logical axes of its parent.
    pub item_style: Option<taffy::Style>,
    /// `justify-self` and `align-self` as resolved for the container (`resolve_self_alignment`),
    /// which `item_style` has to be given again when it is made.
    pub resolved_self: (
        Option<crate::style::properties::specified::SelfAlignment>,
        Option<crate::style::properties::specified::SelfAlignment>,
    ),
    pub content: Content,
    /// Whether an anonymous cell’s row height is indefinite for percentage resolution.
    pub table_cell_height_is_indefinite: bool,
    /// The children of the node in document order, including the out-of-flow ones. A node with
    /// inline content only has out-of-flow children.
    child_cursor: Cell<Option<ChildCursor>>,
    /// The `inline-block` boxes in the inline content of this node. They are not children of
    /// the node but laid out on their own (see [`UmbruchTree::layout_atom`]).
    pub atoms: Vec<NodeId>,
    /// Whether the sizes of the `inline-block` boxes were given to the inline context.
    pub atoms_done: bool,
    /// The out-of-flow boxes this node is the containing block of.
    pub hoisted: Vec<NodeId>,
    /// The out-of-flow boxes in an `inline-block` box that no box in it is the containing block
    /// of (as the box was laid out last): the box that has it on a line passes them on.
    pub atom_oof: Vec<OofCandidate>,
    /// How the boxes of a table are arranged in its grid.
    pub table: Option<Box<TableStructure>>,
    /// The tracks of a grid container after layout.
    pub grid_tracks: Option<GridTracks>,
    /// What the grid layout found out about a grid container: the grid areas that the out-of-flow
    /// boxes of the grid are placed in.
    pub detailed: taffy::DetailedLayoutInfo<String>,
    /// Whether the in-flow children are laid out from right to left: the node is a block, flex or
    /// grid container or a table with `direction: rtl`. Taffy only lays out left to right, so the
    /// layout is mirrored afterwards (see [`UmbruchTree::mirror_children`]).
    pub mirror_rtl: bool,
    /// Whether the left and right insets and margins of this out-of-flow box were swapped, because
    /// its parent is mirrored: the box is mirrored with the layout of its containing block.
    pub mirrored_oof: bool,
    /// How far the content of a table cell is moved down in the cell, for `vertical-align:
    /// middle` and `bottom` (the cell box itself fills its row).
    pub content_shift: f32,
    /// Where a table row that is split over pages can be cut, as it is laid out for the last
    /// width of a page that the layout service was asked about (see [`super::rows`]).
    pub row_cuts: Option<Rc<super::rows::RowCuts>>,
    /// The borders of a cell, row, row group or table of a table with collapsing borders (see
    /// [`super::collapse`]).
    pub collapsed:
        Option<crate::layout::components::EdgeValues<crate::layout::components::CollapsedEdge>>,
    /// Where the box is in the flow of the document, if it is part of it (see [`super::flow`]).
    pub span: Option<super::window::Span>,
    /// The style of the box in the window that is shown to Taffy (see [`super::window`]).
    pub window_style: Option<taffy::Style>,
    /// Whether the box is laid out differently in the window than as a whole. Its layouts do not
    /// go to the cache of Taffy.
    pub windowed: bool,
    /// The width the lines of the paragraph were last broken for, and the indent of the first
    /// line, as the measure function was given them when the box was laid out for real.
    pub measured: Option<(f32, f32)>,
    /// What the floats of its block formatting context take of the lines of this paragraph, as
    /// the last pass over the context found (see [`UmbruchTree::refine_float_shapes`]).
    pub float_shape: Vec<LineShape>,
    /// Whether the paragraph was cleared because its first line did not fit beside floats.
    pub float_clear: bool,
    /// The shape that the lines of the paragraph were last broken for (see
    /// [`InlineFormattingContext::shape`]), as `measured` is the width.
    pub shape: Vec<LineShape>,
    /// The inline context of a box with `inline-block` boxes as it was before their widths were
    /// applied, and the line width and the height that the boxes were laid out for. Together
    /// they let a layout at another width size the boxes again (see [`super::subtree`]).
    pub atoms_before: Option<Box<(crate::layout::inline::ParagraphCopy, f32, Option<f32>)>>,
    /// What a container with columns knows about them, if the box is one (see [`super::columns`]).
    pub columns: Option<Box<super::columns::ColumnsNode>>,
    pub cache: Cache,
    pub layout: Layout,
}

/// Packs a Specs identity into the opaque key accepted by Taffy.
pub(super) fn node_id(entity: Entity) -> NodeId {
    let generation = u64::from(entity.r#gen().id() as u32);
    NodeId::from((generation << 32) | u64::from(entity.id()))
}

/// The effective Taffy relationship for parents whose children differ from the CSS box tree.
#[derive(Clone, Copy)]
pub(super) struct TaffyHierarchy;

/// Layout state in construction order. The sparse index translates entity-backed IDs to
/// dense slots, which also serve as the pagination kernel's local box references.
pub(super) struct LayoutNodes<'w> {
    pub hierarchy: Hierarchy<'w>,
    overrides: WriteHierarchy<'w, TaffyHierarchy>,
    dense: Vec<Node>,
    slots: Vec<Option<NonZeroU32>>,
}

impl<'w> LayoutNodes<'w> {
    pub(super) fn new(
        hierarchy: Hierarchy<'w>,
        mut overrides: WriteHierarchy<'w, TaffyHierarchy>,
    ) -> Self {
        overrides.clear();
        Self {
            hierarchy,
            overrides,
            dense: Vec::new(),
            slots: Vec::new(),
        }
    }

    pub(super) fn has_child_override(&self, id: NodeId) -> bool {
        self.overrides.parent(self[id].entity).is_some()
    }

    fn sibling_links(&self, id: NodeId) -> SiblingLinks<'_, 'w> {
        if self.has_child_override(id) {
            SiblingLinks::Taffy(&self.overrides)
        } else {
            SiblingLinks::Css(&self.hierarchy)
        }
    }

    pub(super) fn children(&self, id: NodeId) -> ChildIter<'_, 'w> {
        let entity = self[id].entity;
        let links = self.sibling_links(id);
        let (front, back) = match links {
            SiblingLinks::Css(tree) => tree.parent(entity).map_or((None, None), |parent| {
                (parent.first_child(), parent.last_child())
            }),
            SiblingLinks::Taffy(tree) => tree.parent(entity).map_or((None, None), |parent| {
                (parent.first_child(), parent.last_child())
            }),
        };
        ChildIter::Ecs { links, front, back }
    }

    pub(super) fn child_count(&self, id: NodeId) -> usize {
        let entity = self[id].entity;
        if let Some(parent) = self.overrides.parent(entity) {
            parent.child_count()
        } else {
            self.hierarchy
                .parent(entity)
                .map_or(0, |parent| parent.child_count())
        }
    }

    /// Records even an empty override, so an emptied parent does not fall back to its CSS children.
    pub(super) fn replace_children(
        &mut self,
        id: NodeId,
        children: impl IntoIterator<Item = NodeId>,
    ) {
        let entity = self[id].entity;
        self.overrides.ensure_parent(entity);
        self.overrides.clear_children(entity);
        for child in children {
            let child = self[child].entity;
            self.overrides.append_child(entity, child);
        }
        self[id].child_cursor.set(None);
    }

    pub(super) fn remove_child(&mut self, parent: NodeId, child: NodeId) {
        if self.has_child_override(parent) {
            let entity = self[child].entity;
            self.overrides.detach(entity);
            self[parent].child_cursor.set(None);
        } else {
            let children: Vec<_> = self.children(parent).filter(|&id| id != child).collect();
            self.replace_children(parent, children);
        }
    }

    fn push(&mut self, node: Node) -> NodeId {
        let entity_index = node.entity.id() as usize;
        if entity_index >= self.slots.len() {
            self.slots.resize(entity_index + 1, None);
        }
        let slot = &mut self.slots[entity_index];
        assert!(slot.is_none(), "entity already has a layout node");
        *slot = Some(
            NonZeroU32::new(u32::try_from(self.dense.len() + 1).expect("too many layout nodes"))
                .unwrap(),
        );
        let id = node_id(node.entity);
        self.dense.push(node);
        id
    }

    fn find_slot(&self, id: NodeId) -> Option<usize> {
        let entity_index = u64::from(id) as u32 as usize;
        let slot = (self.slots.get(entity_index).copied().flatten()?.get() - 1) as usize;
        (node_id(self.dense[slot].entity) == id).then_some(slot)
    }

    pub(super) fn slot(&self, id: NodeId) -> usize {
        self.find_slot(id).expect("unknown layout node")
    }

    pub(super) fn len(&self) -> usize {
        self.dense.len()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Node> {
        self.dense.iter()
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.dense.iter().map(|node| node_id(node.entity))
    }

    pub(super) fn id_at(&self, slot: usize) -> NodeId {
        node_id(self.dense[slot].entity)
    }

    pub(super) fn box_ref(&self, id: NodeId) -> BoxRef {
        BoxRef(self.slot(id) as u32)
    }

    pub(super) fn id_for_box(&self, reference: BoxRef) -> NodeId {
        self.id_at(reference.0 as usize)
    }
}

impl Index<NodeId> for LayoutNodes<'_> {
    type Output = Node;

    fn index(&self, id: NodeId) -> &Node {
        &self.dense[self.slot(id)]
    }
}

impl IndexMut<NodeId> for LayoutNodes<'_> {
    fn index_mut(&mut self, id: NodeId) -> &mut Node {
        let slot = self.slot(id);
        &mut self.dense[slot]
    }
}

pub(super) struct UmbruchTree<'a, 'w> {
    pub nodes: LayoutNodes<'w>,
    pub computed_values: &'a ReadStorage<'w, ComputedValues>,
    pub inline_ctxs: &'a mut WriteStorage<'w, InlineFormattingContext>,
    /// The break points of the paragraphs of `inline_ctxs`.
    pub break_points: &'a mut crate::layout::inline::BreakPointStore,
    pub intrinsic_sizes: &'a mut WriteStorage<'w, IntrinsicSize>,
    pub images: &'a ReadStorage<'w, ImageBox>,
    pub canvases: &'a ReadStorage<'w, crate::layout::components::CanvasSize>,
    pub text_runs: &'a ReadStorage<'w, TextRun>,
    pub aligns: &'a ReadStorage<'w, crate::layout::components::VerticalAlignment>,
    pub table_spans: &'a ReadStorage<'w, TableCellSpan>,
    /// The `<col>` and `<colgroup>` elements of each table, in column order.
    pub table_columns: &'a ReadStorage<'w, TableColumns>,
    /// The line width to use for the `inline-block` boxes of an inline context if its width is
    /// not known when it is first measured.
    pub fallback_line_width: f32,
    /// The width of the last document laid out as a root: the layout caches of the boxes and
    /// the line widths of the paragraphs depend on it, so they are cleared when it changes.
    pub(super) root_layout_width: Option<u32>,
    /// Whether the document is being measured for the width it needs (a document that is
    /// cropped): the `inline-block` boxes are then laid out with no limit for a `MaxContent`
    /// width, which has no width to fall back to.
    pub measuring_max_content: bool,
    /// How many probes of intrinsic widths are laying out `inline-block` boxes: the boxes inside
    /// of those are laid out for the probe, and their widths are not settled by it.
    pub atom_probes: u32,
    /// Whether the document has floats beside the text.
    pub side_floats: bool,
    /// The window that Taffy is shown, if any.
    pub window: Option<super::window::Window>,
    /// The boxes that are laid out differently in the window.
    pub windowed: Vec<NodeId>,
    /// The lines of the paragraphs: by the box, the break that the lines start at and the width
    /// they are broken for.
    pub lines: LineCache,
    /// The flow of the document, once it is made: the columns are chosen from the flows of the
    /// containers in it.
    pub flow: Option<Rc<super::flow::Flow>>,
    /// The height of the initial containing block of the galleys.
    pub icb_height: f32,
    /// The height of the content area of the page that is being laid out (a repeated header is
    /// at most a quarter of it).
    pub page_block_size: f32,
    /// The container with columns that is laid out as a plain block, to find the extents of its
    /// content for the width of a column (see [`super::subtree`]).
    pub plain_root: Option<NodeId>,
    /// The fragments of the containers with columns that are on the page that is laid out: for
    /// every container, the arguments that the kernel asked the layout service about its
    /// fragment with (see [`super::columns`]).
    pub page_fragments: HashMap<NodeId, super::columns::FragmentKey>,
    /// The most lines more or fewer than the best breaking that the paragraphs may have (the pages
    /// choose, see `looseness`), and the way that the paragraphs of the page that is laid out are
    /// broken, if it is not the first: the number in the list of the ways of the paragraph.
    pub paragraph_variants: u32,
    /// The ways to break paragraphs that the pages and the columns choose among.
    pub variants_config: umbruch_paginate::Variants,
    /// How many fragments of a container that end earlier than the one that fills the page the
    /// kernel is given (see `LayoutService::fragment`).
    pub earlier_fragments: u32,
    pub page_variants: HashMap<NodeId, usize>,
}

// --- building the tree ---

impl<'a, 'w> UmbruchTree<'a, 'w> {
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    pub(super) fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id]
    }

    /// The style of a box as an item of its parent: in the logical axes of the parent.
    fn item_style(&self, id: NodeId) -> &taffy::Style {
        let node = self.node(id);
        node.item_style
            .as_ref()
            .unwrap_or_else(|| self.active_style(id))
    }

    /// Finds the orthogonal flows in the tree below `id` (which is laid out in `parent`'s flow):
    /// a box whose flow is vertical in a horizontal one, or horizontal in a vertical one.
    /// The way that the paragraph in the box is broken on the page that is laid out (its number
    /// in the list of ways, 0 for the first), and the most lines more or fewer than the best
    /// breaking that the list has.
    pub(super) fn variant_of(&self, id: NodeId) -> (usize, u32) {
        let looseness = self
            .computed_values
            .get(self.node(id).entity)
            .map_or(0, |style| style.page.looseness as u32);
        (
            self.page_variants.get(&id).copied().unwrap_or(0),
            self.paragraph_variants.min(looseness),
        )
    }

    /// Notes whether the document has floats beside the text (`float: left` and `right`).
    pub(super) fn link_floats(&mut self, id: NodeId) {
        if self.node(id).style.float.is_floated() {
            self.side_floats = true;
        }
        for child in self.nodes.children(id).collect::<Vec<_>>() {
            self.link_floats(child);
        }
    }

    /// Finds out what the floats take of the lines of the paragraphs in the block formatting
    /// context of `root`, from the layout that Taffy has just made of it: Taffy places the floats
    /// and the paragraphs, and a paragraph is as high as its lines, which depend on how wide the
    /// room beside the floats is at their height. If a paragraph has another shape than it was
    /// laid out for, the caches of the context are cleared, and the context needs a new layout.
    pub(super) fn refine_float_shapes(&mut self, root: NodeId, first_pass: bool) -> bool {
        struct Collected {
            // (left, right, top, bottom) of the margin boxes, and whether the float is at the left
            floats: Vec<(f32, f32, f32, f32, bool)>,
            // the content boxes of the paragraphs: (node, left, top, width), and the boxes
            // between the paragraph and the root of the context
            paragraphs: Vec<(NodeId, f32, f32, f32, f32, Vec<NodeId>)>,
            path: Vec<NodeId>,
            // every box of the context that Taffy placed beside the floats
            visited: Vec<NodeId>,
            // a float whose width is `stretch`
            stretched: bool,
        }
        fn collect(tree: &UmbruchTree<'_, '_>, id: NodeId, x: f32, y: f32, out: &mut Collected) {
            out.path.push(id);
            out.visited.push(id);
            // (only what the window shows: a float that is on another page does not shape the lines
            // of this one, whatever it has in the layout of the whole document)
            for child in tree.window_children(id).collect::<Vec<_>>() {
                let node = tree.node(child);
                let layout = &node.layout;
                let (left, top) = (x + layout.location.x, y + layout.location.y);
                if node.style.display == taffy::Display::None
                    || node.style.position == taffy::Position::Absolute
                {
                    continue;
                }
                if node.style.float.is_floated() {
                    out.stretched |= node.style.size.width.is_stretch();
                    out.floats.push((
                        left - layout.margin.left,
                        left + layout.size.width + layout.margin.right,
                        top - layout.margin.top,
                        top + layout.size.height + layout.margin.bottom,
                        node.style.float == taffy::Float::Left,
                    ));
                    continue;
                }
                match node.content {
                    Content::Inline => {
                        let inset_left = layout.border.left + layout.padding.left;
                        let inset_top = layout.border.top + layout.padding.top;
                        let width = layout.size.width
                            - inset_left
                            - layout.border.right
                            - layout.padding.right;
                        out.visited.push(child);
                        let height = layout.size.height
                            - inset_top
                            - layout.border.bottom
                            - layout.padding.bottom;
                        out.paragraphs.push((
                            child,
                            left + inset_left,
                            top + inset_top,
                            width,
                            height,
                            out.path.clone(),
                        ));
                    }
                    Content::Blocks
                        if node.style.display == taffy::Display::Block
                            && node.columns.is_none()
                            && !node.orthogonal
                            && !node.style.overflow.x.is_scroll_container()
                            && !node.style.overflow.y.is_scroll_container() =>
                    {
                        collect(tree, child, left, top, out)
                    }
                    _ => {}
                }
            }
            out.path.pop();
        }
        let mut out = Collected {
            floats: vec![],
            paragraphs: vec![],
            path: vec![],
            visited: vec![],
            stretched: false,
        };
        collect(self, root, 0.0, 0.0, &mut out);
        let mut dirty: Vec<NodeId> = vec![];
        for (id, left, top, width, height, path) in &out.paragraphs {
            let (id, left, top, width, height) = (*id, *left, *top, *width, *height);
            let entity = self.node(id).entity;
            let strut = self
                .inline_ctxs
                .get(entity)
                .map_or(0.0, |ifc| ifc.strut.0.to_px() + ifc.strut.1.to_px());
            let mut shape = vec![];
            if strut > 0.0 && !out.floats.is_empty() {
                let bottom = out
                    .floats
                    .iter()
                    .filter(|&&(l, r, _, _, _)| r > left && l < left + width)
                    .map(|&(_, _, _, bottom, _)| bottom)
                    .fold(top, f32::max);
                // (a float below the paragraph does not matter until the paragraph reaches it, which
                // the next pass finds out: the shape reaches one line below the lines it has)
                let rows = ((bottom - top) / strut)
                    .ceil()
                    .max(0.0)
                    .min((height / strut).ceil() + 1.0) as usize;
                for row in 0..rows {
                    let (band_top, band_bottom) =
                        (top + row as f32 * strut, top + (row + 1) as f32 * strut);
                    let (mut at_left, mut at_right) = (0.0f32, 0.0f32);
                    for &(l, r, t, b, is_left) in &out.floats {
                        // (a float that only touches the band, within rounding, is not beside it)
                        if t < band_bottom - 0.01 && b > band_top + 0.01 {
                            if is_left {
                                at_left = at_left.max((r - left).clamp(0.0, width));
                            } else {
                                at_right = at_right.max((left + width - l).clamp(0.0, width));
                            }
                        }
                    }
                    shape.push(LineShape {
                        offset: PixelLength::from_px(at_left),
                        reduction: PixelLength::from_px(at_left + at_right),
                    });
                }
                while shape
                    .last()
                    .is_some_and(|line| *line == LineShape::default())
                {
                    shape.pop();
                }
            }
            // A first line that does not fit beside the floats moves below them (CSS 2 9.5):
            // the paragraph is cleared, as far as the floats reach.
            if let Some(first) = shape.first() {
                let first_piece = self.inline_ctxs.get(entity).map_or(0.0, |ifc| {
                    ifc.view(self.break_points).first_piece_width().to_px()
                });
                if !self.node(id).float_clear
                    && first_piece > width - first.reduction.to_px() + 0.01
                    && first_piece <= width + 0.01
                {
                    let node = self.node_mut(id);
                    node.float_clear = true;
                    node.style.clear = taffy::Clear::Both;
                    if let Some(item) = node.item_style.as_mut() {
                        item.clear = taffy::Clear::Both;
                    }
                    dirty.push(id);
                    dirty.extend_from_slice(path);
                }
            }
            if self.node(id).float_shape != shape {
                self.node_mut(id).float_shape = shape;
                dirty.push(id);
                dirty.extend_from_slice(path);
            }
        }
        // (what Taffy placed beside the floats depends on where they are: the whole context is
        // laid out again)
        // (a stretched float is first sized before the floats beside it are placed: once more)
        let redo = first_pass && out.stretched;
        if !dirty.is_empty() || redo {
            for &id in &out.visited {
                self.node_mut(id).cache.clear();
            }
        }
        !dirty.is_empty() || redo
    }

    pub(super) fn mark_orthogonal(&mut self, id: NodeId, parent: Flow) {
        let flow = self.node(id).flow;
        if flow.is_vertical() != parent.is_vertical() {
            let entity = self.node(id).entity;
            let item = self
                .computed_values
                .get(entity)
                .map(|style| taffy_style_in(style, parent));
            let node = self.node_mut(id);
            node.orthogonal = true;
            node.item_style = item;
            let (justify, align) = node.resolved_self;
            if let Some(style) = node.item_style.as_mut() {
                if let Some(value) = justify {
                    style.justify_self = super::style::self_alignment(value);
                }
                if let Some(value) = align {
                    style.align_self = super::style::self_alignment(value);
                }
            }
        }
        for child in self.nodes.children(id).collect::<Vec<_>>() {
            self.mark_orthogonal(child, flow);
        }
        // the `inline-block` boxes of the lines of the box
        for atom in self.node(id).atoms.clone() {
            self.mark_orthogonal(atom, flow);
        }
    }

    pub(super) fn new_node(&mut self, entity: Entity, content: Content) -> NodeId {
        let flow = self
            .computed_values
            .get(entity)
            .map_or(Flow::default(), |style| Flow::from(style.text.writing_mode));
        let style = self
            .computed_values
            .get(entity)
            .map(|style| taffy_style_in(style, flow))
            .unwrap_or_default();
        self.nodes.push(Node {
            entity,
            style,
            flow,
            orthogonal: false,
            item_style: None,
            resolved_self: (None, None),
            content,
            table_cell_height_is_indefinite: false,
            child_cursor: Cell::new(None),
            atoms: vec![],
            atoms_done: false,
            hoisted: vec![],
            atom_oof: vec![],
            table: None,
            grid_tracks: None,
            detailed: taffy::DetailedLayoutInfo::None,
            mirror_rtl: false,
            mirrored_oof: false,
            content_shift: 0.0,
            row_cuts: None,
            collapsed: None,
            span: None,
            window_style: None,
            windowed: false,
            measured: None,
            float_shape: vec![],
            float_clear: false,
            shape: vec![],
            atoms_before: None,
            columns: None,
            cache: Cache::new(),
            layout: Layout::new(),
        })
    }

    /// Prepares layout state for an ECS box and its descendants.
    pub fn prepare_box(&mut self, entity: Entity) -> NodeId {
        let id = self.new_node(entity, Content::Blocks);
        let parent = self.nodes.hierarchy.parent(entity);
        let mut next = parent.and_then(|parent| parent.first_child());
        while let Some(child) = next {
            next = self
                .nodes
                .hierarchy
                .child(child)
                .and_then(|links| links.next_sibling());
            self.prepare_box(child);
        }

        if self.inline_ctxs.contains(entity) || parent.is_none() {
            self.make_leaf(id);
        }
        if self
            .computed_values
            .get(entity)
            .is_some_and(|style| style.box_.display.is_table())
        {
            self.build_table(id);
        }
        self.apply_order(id);
        self.resolve_self_alignment(id);
        self.prepare_right_to_left(id);
        id
    }

    /// Puts the items of a flex or grid container in the order that `order` gives them: the items
    /// with a smaller `order` come first, those with the same one stay in document order. (The
    /// out-of-flow children are no items and stay where they are.)
    fn apply_order(&mut self, id: NodeId) {
        let is_container = self
            .computed_values
            .get(self.node(id).entity)
            .is_some_and(|style| style.box_.display.is_flex_or_grid());
        if !is_container {
            return;
        }
        let order = |tree: &Self, child: NodeId| {
            tree.computed_values
                .get(tree.node(child).entity)
                .map_or(0, |style| style.layout.order)
        };
        let in_flow = |child| self.node(child).style.position != taffy::Position::Absolute;
        if self
            .nodes
            .children(id)
            .filter(|&child| in_flow(child))
            .map(|child| order(self, child))
            .is_sorted()
        {
            return;
        }
        let children: Vec<_> = self.nodes.children(id).collect();
        let slots: Vec<usize> = (0..children.len())
            .filter(|&index| in_flow(children[index]))
            .collect();
        let mut items: Vec<NodeId> = slots.iter().map(|&index| children[index]).collect();
        items.sort_by_key(|&item| order(self, item));
        let mut children = children;
        for (&slot, item) in slots.iter().zip(items) {
            children[slot] = item;
        }
        self.nodes.replace_children(id, children);
    }

    /// Resolves `left`, `right`, `self-start` and `self-end` of `justify-self` and `align-self`
    /// of the children of a flex or grid container: they depend on the writing mode and the
    /// direction of the container and the child, and become `start` or `end` of the container.
    fn resolve_self_alignment(&mut self, id: NodeId) {
        use crate::style::properties::computed::ComputedValues;
        use crate::style::properties::specified::{Direction, SelfAlignment};
        let Some(container) = self.computed_values.get(self.node(id).entity) else {
            return;
        };
        // (a block container aligns its children in the inline axis only, with `justify-self`;
        // the boxes that it is the containing block of can use both)
        let flex_or_grid = container.box_.display.is_flex_or_grid();
        #[derive(PartialEq, Clone, Copy)]
        enum Side {
            Left,
            Right,
            Top,
            Bottom,
        }
        let side = |style: &ComputedValues, inline: bool| -> Side {
            let flow = Flow::from(style.text.writing_mode);
            let rtl = style.text.direction == Direction::Rtl;
            match (flow, inline) {
                (Flow::HorizontalTb, true) => {
                    if rtl {
                        Side::Right
                    } else {
                        Side::Left
                    }
                }
                (Flow::HorizontalTb, false) => Side::Top,
                (_, true) => {
                    if rtl {
                        Side::Bottom
                    } else {
                        Side::Top
                    }
                }
                (Flow::VerticalRl, false) => Side::Right,
                (_, false) => Side::Left,
            }
        };
        let container_flow = Flow::from(container.text.writing_mode);
        let container_rtl = container.text.direction == Direction::Rtl;
        let container_inline = side(container, true);
        let container_block = side(container, false);
        let mut updates = vec![];
        for child in self.nodes.children(id) {
            let Some(style) = self.computed_values.get(self.node(child).entity) else {
                continue;
            };
            let same_orientation =
                Flow::from(style.text.writing_mode).is_vertical() == container_flow.is_vertical();
            let resolve = |value: SelfAlignment, justify: bool| -> Option<SelfAlignment> {
                let (container_start, own_start) = if justify {
                    (container_inline, side(style, same_orientation))
                } else {
                    (container_block, side(style, !same_orientation))
                };
                Some(match value {
                    SelfAlignment::SelfStart => {
                        if container_start == own_start {
                            SelfAlignment::Start
                        } else {
                            SelfAlignment::End
                        }
                    }
                    SelfAlignment::SelfEnd => {
                        if container_start == own_start {
                            SelfAlignment::End
                        } else {
                            SelfAlignment::Start
                        }
                    }
                    // only in a horizontal inline axis; elsewhere they behave as `start`
                    SelfAlignment::Left | SelfAlignment::Right if !justify => return None,
                    SelfAlignment::Left | SelfAlignment::Right => {
                        let left = value == SelfAlignment::Left;
                        if container_flow.is_vertical() {
                            // (the inline axis is not horizontal: the sides count as the
                            // start and the end of the axis)
                            if left {
                                SelfAlignment::Start
                            } else {
                                SelfAlignment::End
                            }
                        } else if left != container_rtl {
                            SelfAlignment::Start
                        } else {
                            SelfAlignment::End
                        }
                    }
                    _ => return None,
                })
            };
            let mut justify = resolve(style.layout.justify_self, true);
            // In a vertical flow with `direction: rtl` the inline axis runs upwards: `start` is at
            // the bottom (the sides that `resolve` gave are physical already).
            if !flex_or_grid && container_flow.is_vertical() && container_rtl {
                let flip = |value: SelfAlignment| match value {
                    SelfAlignment::Start => SelfAlignment::End,
                    SelfAlignment::End => SelfAlignment::Start,
                    value => value,
                };
                justify = match style.layout.justify_self {
                    SelfAlignment::Start | SelfAlignment::End => {
                        Some(flip(style.layout.justify_self))
                    }
                    SelfAlignment::LastBaseline(_) => Some(SelfAlignment::Start),
                    SelfAlignment::Baseline | SelfAlignment::FirstBaseline(_)
                        if self.node(child).style.position == taffy::Position::Absolute =>
                    {
                        Some(SelfAlignment::End)
                    }
                    SelfAlignment::SelfStart | SelfAlignment::SelfEnd => justify.map(flip),
                    _ => justify,
                };
            }
            let align =
                if flex_or_grid || self.node(child).style.position == taffy::Position::Absolute {
                    resolve(style.layout.align_self, false)
                } else {
                    None
                };
            if justify.is_some() || align.is_some() {
                updates.push((child, justify, align));
            }
        }
        for (child, justify, align) in updates {
            let node = self.node_mut(child);
            node.resolved_self = (justify, align);
            for style in std::iter::once(&mut node.style).chain(node.item_style.iter_mut()) {
                if let Some(value) = justify {
                    style.justify_self = super::style::self_alignment(value);
                }
                if let Some(value) = align {
                    style.align_self = super::style::self_alignment(value);
                }
            }
        }
    }

    /// Prepares a right-to-left box with block-level children (a block, flex or grid container,
    /// or a table) for being mirrored after layout: margins are physical, so the left and right
    /// margins of its in-flow children are swapped, to end up on the correct side again when the
    /// layout is mirrored.
    ///
    /// For a block container, the mirroring puts a block narrower than the container at its
    /// right edge, as CSS 2 resolves over-constrained margins in right-to-left containers.
    /// (Floats would have to be mirrored back, but they are not supported.)
    fn prepare_right_to_left(&mut self, id: NodeId) {
        let node = self.node(id);
        let rtl = self.computed_values.get(node.entity).is_some_and(|style| {
            style.text.direction == crate::style::properties::specified::Direction::Rtl
        });
        // (the children of the inline content of a box are out-of-flow boxes)
        let has_block_children = matches!(node.content, Content::Blocks | Content::Table)
            || (node.content == Content::Inline && self.nodes.children(id).next().is_some());
        // in a vertical flow, `direction` would run the lines upwards, which is not supported
        if !rtl || !has_block_children || node.flow.is_vertical() {
            return;
        }
        self.node_mut(id).mirror_rtl = true;
        let container_positioned = self.node(id).style.position != taffy::Position::Static;
        for child in self.nodes.children(id).collect::<Vec<_>>() {
            let node = self.node_mut(child);
            let style = &mut node.style;
            if style.position == taffy::Position::Absolute {
                // The box is laid out left to right and mirrored with its containing block (see
                // `mirror_hoisted`), so what is physical swaps sides. Its grid area and its
                // static position are logical and need no change. That only works when the
                // container is the containing block of the box; otherwise it is laid out as
                // before, in the frame of the box that is.
                if container_positioned {
                    std::mem::swap(&mut style.margin.left, &mut style.margin.right);
                    std::mem::swap(&mut style.inset.left, &mut style.inset.right);
                    node.mirrored_oof = true;
                }
                continue;
            }
            std::mem::swap(&mut style.margin.left, &mut style.margin.right);
            // the offset of a relatively positioned box is mirrored with the layout, too
            if style.position == taffy::Position::Relative {
                std::mem::swap(&mut style.inset.left, &mut style.inset.right);
            }
        }
    }

    /// Mirrors the in-flow children of a right-to-left container (see `Node::mirror_rtl`) in its
    /// content box, so that the first column or flex item is at the right. `width` is the width
    /// of the border box of the container and `parent_width` the width that percentages of its
    /// padding refer to.
    ///
    /// This is called right after the container is laid out, before its parent stores its
    /// layout, so the border and padding are resolved from the style.
    pub(super) fn mirror_children(&mut self, id: NodeId, width: f32, parent_width: Option<f32>) {
        if !self.node(id).mirror_rtl {
            return;
        }
        let style = &self.node(id).style;
        let resolve = |lp: taffy::style::LengthPercentage| {
            let raw = lp.into_raw();
            if raw.tag() == taffy::CompactLength::LENGTH_TAG {
                raw.value()
            } else if raw.tag() == taffy::CompactLength::PERCENT_TAG {
                raw.value() * parent_width.unwrap_or(0.0)
            } else {
                0.0
            }
        };
        let content_left = resolve(style.border.left) + resolve(style.padding.left);
        let content_right = width - resolve(style.border.right) - resolve(style.padding.right);
        for child in self.window_children(id).collect::<Vec<_>>() {
            let node = self.node_mut(child);
            if node.style.position == taffy::Position::Absolute
                || node.style.display == taffy::Display::None
            {
                continue;
            }
            let x = node.layout.location.x;
            node.layout.location.x = content_left + content_right - x - node.layout.size.width;
            // the margins were swapped for the layout (`prepare_right_to_left`): the used values
            // are the ones of the sides that they are on now
            let margin = &mut node.layout.margin;
            std::mem::swap(&mut margin.left, &mut margin.right);
        }
    }

    /// Mirrors the out-of-flow boxes that a right-to-left container is the containing block of
    /// and that were prepared for it (see `Node::mirrored_oof`) in its padding box.
    pub(super) fn mirror_hoisted(&mut self, id: NodeId, width: f32) {
        if !self.node(id).mirror_rtl {
            return;
        }
        let style = &self.node(id).style;
        let border = |lp: taffy::style::LengthPercentage| {
            let raw = lp.into_raw();
            if raw.tag() == taffy::CompactLength::LENGTH_TAG {
                raw.value()
            } else {
                0.0
            }
        };
        let left = border(style.border.left);
        let right = width - border(style.border.right);
        for child in self.node(id).hoisted.clone() {
            let node = self.node_mut(child);
            if !node.mirrored_oof {
                continue;
            }
            node.layout.location.x = left + right - node.layout.location.x - node.layout.size.width;
            let margin = &mut node.layout.margin;
            std::mem::swap(&mut margin.left, &mut margin.right);
        }
    }

    /// Sets up the sizing of a replaced box or imports the atomic boxes measured in its lines.
    fn make_leaf(&mut self, id: NodeId) {
        let entity = self.node(id).entity;
        let Some(ifc) = self.inline_ctxs.get(entity) else {
            // A box with an intrinsic size (such as a `<math>` element) is sized like a replaced
            // element: an `auto` width is its intrinsic width instead of the container's width.
            let image = self
                .images
                .get(entity)
                .map(|image| (image.width, image.height));
            // a `<canvas>` has the ratio of its size, like an image
            let canvas = self
                .canvases
                .get(entity)
                .map(|canvas| (canvas.width, canvas.height));
            let ratioless = self
                .canvases
                .get(entity)
                .is_some_and(|canvas| canvas.ratioless);
            let replaced =
                image.is_some() || canvas.is_some() || self.intrinsic_sizes.get(entity).is_some();
            let image = image.or(canvas);
            // `aspect-ratio: auto` (also `auto <ratio>`) leaves the ratio of an image to the image
            let natural_ratio = self
                .computed_values
                .get(entity)
                .is_none_or(|style| style.box_.aspect_ratio.auto);
            let node = self.node_mut(id);
            if image.is_some() && natural_ratio {
                node.style.aspect_ratio = None;
            }
            node.content = Content::Replaced;
            node.style.item_is_replaced = replaced;
            // An image keeps its proportions when only one of its sides is given.
            // (when both are given, the ratio has nothing to do: it would only raise the minimum
            // size that an `auto` minimum takes from it)
            // With nothing but the size of the image, the ratio would only be applied to the
            // border box, which has the padding and border in one axis only: a box that is wider
            // by the padding on the right would be taller by it too.
            // A length for one side of a content box gives the other side directly: taffy
            // would apply the ratio to the border box.
            if let Some((width, height)) = image.filter(|&(w, h)| w > 0.0 && h > 0.0 && !ratioless)
            {
                // (with limits, the proportions are kept by `compute_replaced_layout`)
                let unlimited = node.style.min_size.width.is_auto()
                    && node.style.min_size.height.is_auto()
                    && node.style.max_size.width.is_auto()
                    && node.style.max_size.height.is_auto();
                if natural_ratio
                    && unlimited
                    && node.style.box_sizing == taffy::BoxSizing::ContentBox
                    && !node.flow.is_vertical()
                {
                    let length = |dimension: taffy::Dimension| {
                        let raw = dimension.into_raw();
                        (raw.tag() == taffy::CompactLength::LENGTH_TAG).then(|| raw.value())
                    };
                    let (known_width, known_height) = (
                        length(node.style.size.width),
                        length(node.style.size.height),
                    );
                    let (inline, block) = node.flow.swap((width, height));
                    match (known_width, known_height) {
                        (Some(w), None) if node.style.size.height.is_auto() => {
                            node.style.size.height = taffy::Dimension::length(w * block / inline);
                        }
                        (None, Some(h)) if node.style.size.width.is_auto() => {
                            node.style.size.width = taffy::Dimension::length(h * inline / block);
                        }
                        _ => {}
                    }
                }
            }
            let sizes_given = !node.style.size.width.is_auto() && !node.style.size.height.is_auto();
            let constrained = !node.style.size.width.is_auto()
                || !node.style.size.height.is_auto()
                || !node.style.min_size.width.is_auto()
                || !node.style.min_size.height.is_auto()
                || !node.style.max_size.width.is_auto()
                || !node.style.max_size.height.is_auto();
            let nonzero = |lp: taffy::style::LengthPercentage| {
                let raw = lp.into_raw();
                raw.tag() != taffy::CompactLength::LENGTH_TAG || raw.value() != 0.0
            };
            let has_edges = [node.style.padding, node.style.border].iter().any(|edges| {
                [edges.left, edges.right, edges.top, edges.bottom]
                    .into_iter()
                    .any(nonzero)
            });
            if let Some((width, height)) = image.filter(|&(w, h)| w > 0.0 && h > 0.0).filter(|_| {
                natural_ratio && !ratioless && !sizes_given && (constrained || !has_edges)
            }) {
                // the ratio of the logical sides: turned around in a vertical flow
                let (inline, block) = node.flow.swap((width, height));
                node.style.aspect_ratio = Some(inline / block);
            }
            return;
        };
        let atoms: Vec<Entity> = ifc.atom_offsets.iter().map(|&(atom, _)| atom).collect();
        self.node_mut(id).content = Content::Inline;
        for atom in atoms {
            let atom_id = self.prepare_box(atom);
            self.node_mut(id).atoms.push(atom_id);
        }
    }
}

// --- layout of the leaves ---

/// How often a block formatting context is laid out again for the room that its floats leave.
const MAX_FLOAT_PASSES: usize = 6;

/// The value of a `calc()` of a Taffy style, with percentages of `basis`: the pointers are those
/// of [`Calc::as_ptr`], from `style::length_percentage`.
pub(super) fn calc(val: taffy::CalcHandle, basis: f32) -> f32 {
    // SAFETY: umbruch gives Taffy no other `calc()` pointers, and calculations are never freed
    PixelLength(unsafe { Calc::from_ptr(val.ptr()) }.resolve(basis)).to_px()
}

impl UmbruchTree<'_, '_> {
    /// Prepares a layout of the document as a root for `width`: the boxes and the line widths of
    /// the paragraphs can change with the width of the page (see [`Self::ensure_atoms`] and a
    /// `max-width: 100%` on an inline SVG or `inline-block` box), so the caches and the measured
    /// widths of another width are cleared.
    pub(super) fn set_root_layout_width(&mut self, width: f32) {
        let bits = width.to_bits();
        if self.root_layout_width == Some(bits) {
            return;
        }
        self.root_layout_width = Some(bits);
        let ids: Vec<NodeId> = self.nodes.ids().collect();
        for id in ids {
            let node = self.node_mut(id);
            node.cache.clear();
            node.measured = None;
        }
        self.lines.clear();
    }

    /// Lays out the `inline-block` boxes of an inline context, once, and tells the context their
    /// widths, which it needs to break lines.
    fn ensure_atoms(&mut self, id: NodeId, inputs: &LayoutInput) {
        // A probe of the intrinsic widths lays the boxes out for the room it is given, which is
        // none for min-content, but does not settle their widths: the layout does.
        let own_probe = inputs.known_dimensions.width.is_none()
            && !matches!(inputs.available_space.width, AvailableSpace::Definite(_));
        let probe = own_probe || self.atom_probes > 0;
        let atoms = self.node(id).atoms.clone();
        if atoms.is_empty() {
            if !self.node(id).atoms_done {
                self.node_mut(id).atoms_done = !probe;
            }
            return;
        }
        let style = &self.node(id).style;
        let parent_width = inputs.parent_size.width;
        let inline_extras = (style.padding.resolve_or_zero(parent_width, calc)
            + style.border.resolve_or_zero(parent_width, calc))
        .horizontal_axis_sum();
        // (large, not infinite: the widths are added and subtracted)
        const UNBOUNDED: f32 = 1.0e7;
        let available = match inputs.available_space.width {
            AvailableSpace::MaxContent if self.measuring_max_content => Some(UNBOUNDED),
            other => other.into_option(),
        };
        let line_width = inputs
            .known_dimensions
            .width
            .or(available)
            .map(|width| width - inline_extras)
            // a min-content probe offers no room: the boxes on the lines are as narrow as they
            // can be, and their percentages (`max-width: 100%` on an image) resolve to zero
            .or(matches!(inputs.available_space.width, AvailableSpace::MinContent).then_some(0.0))
            .unwrap_or(self.fallback_line_width)
            .max(0.0);
        // the height of the content box that percentage heights of the boxes on the lines refer
        // to, if the box has a definite height
        let style = &self.node(id).style;
        let height_extras = (style.padding.resolve_or_zero(parent_width, calc)
            + style.border.resolve_or_zero(parent_width, calc))
        .vertical_axis_sum();
        let containing_height = inputs
            .known_dimensions
            .height
            .or_else(|| {
                style
                    .size
                    .height
                    .maybe_resolve(inputs.parent_size.height, calc)
            })
            .map(|height| {
                if style.box_sizing == taffy::BoxSizing::BorderBox
                    || inputs.known_dimensions.height.is_some()
                {
                    height - height_extras
                } else {
                    height
                }
                .max(0.0)
            });
        if self.node(id).atoms_done {
            match self.node(id).atoms_before.as_deref() {
                Some((_, width, height))
                    if *width == line_width && *height == containing_height =>
                {
                    return;
                }
                None => return,
                Some(_) => {}
            }
        }
        self.node_mut(id).atoms_done = !probe;
        // the widths of an earlier probe are taken back: the paragraph gets those of this one
        if let Some(before) = self.node_mut(id).atoms_before.take() {
            let entity = self.node(id).entity;
            if let Some(slot) = self.inline_ctxs.get_mut(entity) {
                before.0.restore(slot, self.break_points);
            }
        }
        let entity = self.node(id).entity;
        if let Some(ifc) = self.inline_ctxs.get(entity) {
            let copy = crate::layout::inline::ParagraphCopy::of(ifc, self.break_points);
            self.node_mut(id).atoms_before = Some(Box::new((copy, line_width, containing_height)));
        }
        self.atom_probes += u32::from(own_probe);
        for &atom in &atoms {
            self.layout_atom(atom, line_width, containing_height);
        }
        self.atom_probes -= u32::from(own_probe);

        let widths = atoms
            .iter()
            .filter_map(|&atom| {
                let atom_entity = self.node(atom).entity;
                Some((atom_entity, self.intrinsic_sizes.get(atom_entity)?.width()?))
            })
            .collect();
        if let Some(ifc) = self.inline_ctxs.get_mut(entity) {
            ifc.apply_atom_widths(self.break_points, &widths);
        }
    }

    /// Lays out an `inline-block` box for a line of the given width and stores the size of its
    /// margin box and its baseline as its [`IntrinsicSize`].
    ///
    /// https://www.w3.org/TR/CSS22/visudet.html#inlineblock-width
    pub(super) fn layout_atom(
        &mut self,
        atom: NodeId,
        line_width: f32,
        containing_height: Option<f32>,
    ) {
        let style = self.item_style(atom);
        // `auto` margins are 0
        let margin = style.margin.resolve_or_zero(Some(line_width), calc);
        let available = (line_width - margin.horizontal_axis_sum()).max(0.0);
        let width_is_auto = style.size.width.is_auto();

        let parent_size = Size {
            width: Some(line_width),
            height: containing_height,
        };
        let size_input = |available_width| LayoutInput {
            run_mode: RunMode::ComputeSize,
            sizing_mode: SizingMode::InherentSize,
            axis: RequestedAxis::Horizontal,
            known_dimensions: Size::NONE,
            known_dimensions_are_definite: Size {
                width: true,
                height: true,
            },
            parent_size,
            available_space: Size {
                width: available_width,
                height: AvailableSpace::MaxContent,
            },
            vertical_margins_are_collapsible: Line::FALSE,
        };
        // (a replaced box with a ratio but no size of its own fills the line, CSS 2.1 10.3.4)
        let ratio_only = self
            .images
            .get(self.node(atom).entity)
            .is_some_and(|image| image.ratio_only);
        let width = if width_is_auto && ratio_only {
            Some(available)
        } else if width_is_auto {
            let min = self
                .compute_child_layout(atom, size_input(AvailableSpace::MinContent))
                .size
                .width;
            let max = self
                .compute_child_layout(atom, size_input(AvailableSpace::MaxContent))
                .size
                .width;
            Some(shrink_to_fit(PixelLength(min), PixelLength(max), PixelLength(available)).to_px())
        } else {
            None
        };

        let output = self.compute_child_layout(
            atom,
            LayoutInput {
                run_mode: RunMode::PerformLayout,
                axis: RequestedAxis::Both,
                known_dimensions: Size {
                    width,
                    height: None,
                },
                available_space: Size {
                    width: AvailableSpace::Definite(available),
                    height: AvailableSpace::MaxContent,
                },
                ..size_input(AvailableSpace::Definite(available))
            },
        );
        // (the boxes that the inline-block is not the containing block of are laid out by the
        // nearest ancestor that is one: the box of the line passes them on)
        self.node_mut(atom).atom_oof = output.oof_candidates.as_slice().to_vec();

        let style = self.item_style(atom);
        let layout = Layout {
            location: Point {
                x: margin.left,
                y: margin.top,
            },
            size: output.size,
            border: style.border.resolve_or_zero(Some(line_width), calc),
            padding: style.padding.resolve_or_zero(Some(line_width), calc),
            margin,
            ..Layout::new()
        };
        self.node_mut(atom).layout = layout;

        let total_width = output.size.width + margin.horizontal_axis_sum();
        let total_height = output.size.height + margin.vertical_axis_sum();
        // the baseline is the baseline of the last line, or the bottom margin edge without lines
        let baseline = output
            .baselines
            .last
            .or(output.baselines.first)
            .map_or(total_height, |baseline| baseline + margin.top);
        let entity = self.node(atom).entity;
        let _ = self.intrinsic_sizes.insert(
            entity,
            IntrinsicSize::SizeWithBaseline {
                width: PixelLength(total_width),
                height: PixelLength(total_height),
                baseline: PixelLength(baseline),
            },
        );
    }

    /// Lays out a box with inline content: its content size is the size of its lines.
    pub(super) fn compute_inline_layout(
        &mut self,
        id: NodeId,
        inputs: LayoutInput,
    ) -> LayoutOutput {
        self.ensure_atoms(id, &inputs);
        let variant = self.variant_of(id);
        // the lines beside floats are narrower (see `refine_float_shapes`)
        let shape = self.node(id).float_shape.clone();
        let entity = self.node(id).entity;
        if let Some(ifc) = self.inline_ctxs.get_mut(entity) {
            if ifc.shape != shape {
                ifc.shape = shape.clone();
            }
        }

        let node = &self.nodes[id];
        let entity = node.entity;
        let ifc = self
            .inline_ctxs
            .get(entity)
            .map(|ifc| ifc.view(self.break_points));
        let text_runs = self.text_runs;
        let intrinsic_sizes = &*self.intrinsic_sizes;
        let aligns = self.aligns;
        let line_cache = &mut self.lines;
        let text_indent = self.computed_values.get(entity).map(|s| s.text.text_indent);
        let run_mode = inputs.run_mode;
        // the lines that the page has of the paragraph, if it is cut (see `super::window`)
        let cut = self.window.as_ref().and_then(|window| window.cut_of(id));
        let style = node.window_style.as_ref().unwrap_or(&node.style);
        // Taffy gives the measure function a known size of the border box (`known`) but the
        // available space of the content box, so the lines must not be broken for `known`
        // itself: a cell that a grid track makes 16px wider than its content would otherwise
        // be measured with fewer lines than it gets when it is laid out for real.
        let horizontal_extras = {
            let parent_width = inputs.parent_size.width;
            (style.padding.resolve_or_zero(parent_width, calc)
                + style.border.resolve_or_zero(parent_width, calc))
            .horizontal_axis_sum()
        };

        // (first baseline, last baseline) relative to the top of the content box
        let mut baselines = None;
        // the width and the indent that the lines were broken for
        let mut measured = None;
        let mut content_sized = false;
        let mut output = compute_leaf_layout(inputs, style, calc, |known, available| {
            let Some(ifc) = ifc else {
                return Size::ZERO;
            };
            let known = Size {
                width: known
                    .width
                    .map(|width| (width - horizontal_extras).max(0.0)),
                height: known.height,
            };
            // Percentages of `text-indent` refer to the width of the box, which is not known
            // when the box is sized by its contents.
            let definite_width = known.width.or(available.width.into_option());
            let indent = match (text_indent, definite_width) {
                (Some(indent), Some(width)) => indent.absolute(PixelLength(width)),
                (Some(indent), None) => indent.without_percentages(),
                (None, _) => PixelLength(0.0),
            };
            let (min, max) = ifc.intrinsic_widths(indent);
            // (a box that Taffy made as wide as its longest line, which is the `max` measured
            // before, may be short of it by the rounding of the sums on the way: that must not
            // break the line)
            let snap = |width: f32| {
                if width < max.to_px() && width + MAX_CONTENT_SLACK >= max.to_px() {
                    max.to_px()
                } else {
                    width
                }
            };
            // The width the lines are broken for. When Taffy lays out the box for real, the
            // definite available space is the width of its content box.
            // (the lines of a box that is sized by its content depend on its content)
            if known.width.is_none()
                && !(matches!(available.width, AvailableSpace::Definite(_))
                    && run_mode == RunMode::PerformLayout)
            {
                content_sized = true;
            }
            let line_width = known.width.map(snap).unwrap_or(match available.width {
                AvailableSpace::Definite(width) if run_mode == RunMode::PerformLayout => {
                    snap(width)
                }
                AvailableSpace::Definite(width) => {
                    shrink_to_fit(min, max, PixelLength(snap(width))).to_px()
                }
                AvailableSpace::MinContent => min.to_px(),
                AvailableSpace::MaxContent => max.to_px(),
            });
            // The width of the content: a box that is sized by its contents is not wider than
            // its longest line
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(width) => {
                    shrink_to_fit(min, max, PixelLength(width)).to_px()
                }
                _ => line_width,
            });
            if run_mode == RunMode::PerformLayout {
                measured = Some((line_width, indent.to_px()));
            }
            let lines = lines_between(
                line_cache,
                ifc,
                entity.id(),
                cut,
                variant,
                PixelLength(line_width),
                indent,
                text_runs,
                intrinsic_sizes,
                aligns,
            );
            let height = lines
                .iter()
                .fold(PixelLength::ZERO, |sum, line| sum + line.height);
            if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
                baselines = Some((
                    first.baseline.to_px(),
                    (height - last.height + last.baseline).to_px(),
                ));
            }
            Size {
                width,
                height: known.height.unwrap_or(height.to_px()),
            }
        });

        let parent_width = inputs.parent_size.width;
        let border = style.border.resolve_or_zero(parent_width, calc);
        let padding = style.padding.resolve_or_zero(parent_width, calc);
        if let Some((first, last)) = baselines {
            let top = border.top + padding.top;
            output.baselines = Baselines {
                first: Some(top + first),
                last: Some(top + last),
            };
        }

        let has_children = self.window_children(id).next().is_some();
        let atom_oof: Vec<OofCandidate> = self
            .node(id)
            .atoms
            .iter()
            .flat_map(|&atom| self.node(atom).atom_oof.iter().copied())
            .collect();
        if inputs.run_mode == RunMode::PerformLayout && (has_children || !atom_oof.is_empty()) {
            // The out-of-flow boxes in inline content are placed as if they were at the start
            // of the content.
            // TODO: use the position in the line where the box was
            let content_left = border.left + padding.left;
            let content_top = border.top + padding.top;
            let static_position = Point {
                x: AxisStaticPosition::from_edge(content_left, AxisStaticEdge::Start),
                y: AxisStaticPosition::from_edge(content_top, AxisStaticEdge::Start),
            };
            let mut order = 0;
            for child in self.window_children(id) {
                output.oof_candidates.push(OofCandidate {
                    node: child,
                    order,
                    position: Position::Absolute,
                    static_position,
                });
                order += 1;
            }
            // (the ones of the inline-block boxes, with the place of the box in the line as
            // approximate as the one of the boxes of the line itself)
            for candidate in atom_oof {
                output.oof_candidates.push(OofCandidate {
                    order,
                    static_position,
                    ..candidate
                });
                order += 1;
            }
            output.oof_positioning_area = Some(OofPositioningArea {
                size: Size {
                    width: output.size.width - border.horizontal_axis_sum(),
                    height: output.size.height - border.vertical_axis_sum(),
                },
                offset: Point {
                    x: border.left,
                    y: border.top,
                },
            });
        }
        if content_sized {
            if let Some(ifc) = self.inline_ctxs.get_mut(entity) {
                ifc.content_sized = true;
            }
        }
        if measured.is_some() {
            self.node_mut(id).measured = measured;
            self.node_mut(id).shape = shape;
        }
        output
    }

    fn compute_replaced_layout(&mut self, id: NodeId, inputs: LayoutInput) -> LayoutOutput {
        let node = &self.nodes[id];
        // An image is as big as the image, however often it was an inline-block atom before (which
        // stores the size of its margin box as its `IntrinsicSize`).
        let image = self
            .images
            .get(node.entity)
            .map(|image| (image.width, image.height));
        // (a `<canvas>` is sized like an image)
        let image = image.or_else(|| {
            self.canvases
                .get(node.entity)
                .map(|canvas| (canvas.width, canvas.height))
        });
        // The padding and border, which the sizes of the content box do not include. (The sizes
        // that Taffy knows are the ones of the border box.)
        let extras = {
            let style = &node.style;
            let basis = inputs.parent_size.width;
            let edges = style.padding.resolve_or_zero(basis, calc)
                + style.border.resolve_or_zero(basis, calc);
            (edges.horizontal_axis_sum(), edges.vertical_axis_sum())
        };
        // An image is as big as its pixels, or as the sizes that are given for it, but within
        // `min-` and `max-width` and `-height`, which then change the other side too (CSS 2.1
        // 10.4: the size keeps its proportions). Only horizontal boxes: the sizes of a vertical
        // flow are turned around.
        let border_box = node.style.box_sizing == taffy::BoxSizing::BorderBox;
        let to_content = |value: Option<f32>, extra: f32| {
            value.map(|value| {
                if border_box {
                    (value - extra).max(0.0)
                } else {
                    value
                }
            })
        };
        let ratio_only = self
            .images
            .get(node.entity)
            .is_some_and(|image| image.ratio_only);
        let limits = image
            .filter(|_| !node.flow.is_vertical() && !ratio_only)
            .map(|natural| {
                // an `aspect-ratio` that is not `auto` replaces the ratio of the image
                let natural = match node.style.aspect_ratio {
                    Some(ratio) if ratio > 0.0 => (natural.0, natural.0 / ratio),
                    _ => natural,
                };
                let parent = inputs.parent_size;
                let style = &node.style;
                let size = |dimension: taffy::Dimension, basis: Option<f32>| {
                    dimension.maybe_resolve(basis, calc)
                };
                let limit = |dimension: taffy::LengthPercentageAuto, basis: Option<f32>| {
                    dimension.maybe_resolve(basis, calc)
                };
                let min = (
                    to_content(limit(style.min_size.width, parent.width), extras.0).unwrap_or(0.0),
                    to_content(limit(style.min_size.height, parent.height), extras.1)
                        .unwrap_or(0.0),
                );
                let max = (
                    to_content(limit(style.max_size.width, parent.width), extras.0)
                        .unwrap_or(f32::INFINITY),
                    to_content(limit(style.max_size.height, parent.height), extras.1)
                        .unwrap_or(f32::INFINITY),
                );
                let mut specified = (
                    to_content(size(style.size.width, parent.width), extras.0),
                    to_content(size(style.size.height, parent.height), extras.1),
                );
                // an `aspect-ratio` without `auto` is the ratio of the border box in a `border-box`
                if let (true, Some(ratio), false) = (
                    border_box,
                    node.style.aspect_ratio,
                    natural_ratio_of(self, node.entity),
                ) {
                    if ratio > 0.0 {
                        match specified {
                            (Some(w), None) => {
                                specified.1 = Some(((w + extras.0) / ratio - extras.1).max(0.0))
                            }
                            (None, Some(h)) => {
                                specified.0 = Some(((h + extras.1) * ratio - extras.0).max(0.0))
                            }
                            _ => {}
                        }
                    }
                }
                if self
                    .canvases
                    .get(node.entity)
                    .is_some_and(|canvas| canvas.ratioless)
                {
                    specified = (
                        specified.0.or(Some(natural.0)),
                        specified.1.or(Some(natural.1)),
                    );
                }
                (natural, specified, min, max)
            });
        // the size of the box, if it has no size from its container yet
        let given = limits.map(|(natural, specified, min, max)| {
            replaced::constrain(natural, specified, min, max)
        });
        let image = match (limits, given) {
            (Some((natural, _, min, max)), _) => {
                Some(replaced::constrain(natural, (None, None), min, max))
            }
            _ => image,
        };
        // the size of an image is physical: in a vertical flow the width is the block size
        let ratioless = self
            .canvases
            .get(node.entity)
            .is_some_and(|canvas| canvas.ratioless);
        // a box without a ratio is the size that its sides give, as a whole
        let image = if ratioless { given.or(image) } else { image };
        let image = image.map(|size| node.flow.swap(size));
        let intrinsic = if image.is_some() {
            None
        } else {
            self.intrinsic_sizes.get(node.entity).copied()
        };
        // The box has the size that its sides and limits give if its container gives it none.
        let own_style = given
            .filter(|_| {
                inputs.known_dimensions.width.is_none() && inputs.known_dimensions.height.is_none()
            })
            .map(|(width, height)| {
                let mut style = node.style.clone();
                let border_box_size =
                    |content: f32, extra: f32| if border_box { content + extra } else { content };
                style.size.width = taffy::Dimension::length(border_box_size(width, extras.0));
                style.size.height = taffy::Dimension::length(border_box_size(height, extras.1));
                // (the limits are in the size now)
                style.min_size = taffy::Size {
                    width: taffy::style_helpers::auto(),
                    height: taffy::style_helpers::auto(),
                };
                style.max_size = taffy::Size {
                    width: taffy::style_helpers::auto(),
                    height: taffy::style_helpers::auto(),
                };
                style.aspect_ratio = None;
                style
            });
        let style = own_style.as_ref().unwrap_or(&node.style);
        // An image with a size on one side only (a flex item whose main size was resolved, or a
        // stretched grid item) has the other side from its proportions.
        // (an `aspect-ratio` that is not `auto` is the ratio instead of the one of the image)
        let ratio = node.style.aspect_ratio.or_else(|| {
            image
                .filter(|&(w, h)| !ratioless && w > 0.0 && h > 0.0)
                .map(|(w, h)| w / h)
        });
        // an `aspect-ratio` without `auto` is the ratio of the box that `box-sizing` gives
        let ratio_extras = if border_box
            && node.style.aspect_ratio.is_some()
            && !natural_ratio_of(self, node.entity)
        {
            (0.0, 0.0)
        } else {
            extras
        };
        let mut output = compute_leaf_layout(inputs, style, calc, |known, available| Size {
            width: known.width.unwrap_or_else(|| match (known.height, ratio) {
                (Some(height), Some(ratio)) => {
                    ((height - ratio_extras.1).max(0.0) * ratio + ratio_extras.0 - extras.0)
                        .max(0.0)
                }
                // a ratio without a size takes the width that is there (none for a box that is
                // sized by its content)
                _ if ratio_only => available
                    .width
                    .into_option()
                    .or(inputs.parent_size.width)
                    .unwrap_or(0.0)
                    .max(0.0),
                _ => image.map_or_else(
                    || intrinsic.and_then(|s| s.width()).map_or(0.0, |w| w.to_px()),
                    |i| i.0,
                ),
            }),
            height: known.height.unwrap_or_else(|| match (known.width, ratio) {
                (Some(width), Some(ratio)) => {
                    ((width - ratio_extras.0).max(0.0) / ratio + ratio_extras.1 - extras.1).max(0.0)
                }
                (None, Some(ratio)) if ratio_only => {
                    available
                        .width
                        .into_option()
                        .or(inputs.parent_size.width)
                        .unwrap_or(0.0)
                        .max(0.0)
                        / ratio
                }
                _ => image.map_or_else(
                    || {
                        intrinsic
                            .and_then(|s| s.height())
                            .map_or(0.0, |h| h.to_px())
                    },
                    |i| i.1,
                ),
            }),
        });
        if let Some(IntrinsicSize::SizeWithBaseline { baseline, .. }) = intrinsic {
            output.baselines = Baselines::from_first(Some(baseline.to_px()));
        }
        output
    }
}

/// Whether the `aspect-ratio` of a box has `auto` (or is not given): the natural ratio of an
/// image then is the one of its content box.
fn natural_ratio_of(tree: &UmbruchTree<'_, '_>, entity: Entity) -> bool {
    tree.computed_values
        .get(entity)
        .is_none_or(|style| style.box_.aspect_ratio.auto)
}

/// A place where a line of a paragraph ends, in the cut of the paragraph that the kernel stores:
/// the break and how the line that ends there fits. The breaking of the rest of the paragraph
/// depends on both, so cuts at the same break that follow lines that fit differently are not the
/// same place.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub(super) struct LineCut {
    pub at: usize,
    pub fitness: u8,
}

impl LineCut {
    pub fn of(cut: umbruch_paginate::Cut) -> LineCut {
        LineCut {
            at: (cut.0 >> 2) as usize,
            fitness: (cut.0 & 3) as u8,
        }
    }

    /// The cut, which is ordered by the break first, so that the cuts of a paragraph are in the
    /// order of the paragraph.
    pub fn cut(self) -> umbruch_paginate::Cut {
        umbruch_paginate::Cut(((self.at as u32) << 2) | u32::from(self.fitness & 3))
    }
}

/// The lines of paragraphs, by the paragraph, the place where they start, and the width.
pub(super) type LineCache = HashMap<(u32, Option<LineCut>, u64), SharedLines>;

/// The lines of a paragraph from one of them to the end: a range of lines that are shared. The
/// lines of a paragraph after a line of the whole paragraph are a part of the lines of the whole
/// paragraph (see [`lines_from`]), so they are not copied: a paragraph of `n` lines would
/// otherwise keep `n²/2` lines in the cache. The ways to break a paragraph share their lines too
/// (see [`variants_from`]).
#[derive(Debug, Clone)]
pub(super) struct SharedLines {
    lines: Rc<[crate::layout::inline::MeasuredLine]>,
    start: usize,
    end: usize,
}

impl SharedLines {
    fn new(lines: &[crate::layout::inline::MeasuredLine]) -> Self {
        SharedLines {
            lines: Rc::from(lines),
            start: 0,
            end: lines.len(),
        }
    }

    /// The lines from the line `start` of these on.
    fn after(&self, start: usize) -> Self {
        SharedLines {
            lines: self.lines.clone(),
            start: self.start + start,
            end: self.end,
        }
    }
}

impl std::ops::Deref for SharedLines {
    type Target = [crate::layout::inline::MeasuredLine];

    fn deref(&self) -> &Self::Target {
        &self.lines[self.start..self.end]
    }
}

thread_local! {
    /// The lines that the paragraphs are broken into, and where the ways to break them end in
    /// them, before the lines are kept (as [`SharedLines`]): one buffer serves every paragraph.
    static MEASURED: std::cell::RefCell<(Vec<crate::layout::inline::MeasuredLine>, Vec<usize>)> = Default::default();
}

/// The lines that `compute` breaks the paragraph `node` into, kept. A paragraph that cannot be
/// broken has no lines.
fn measured_lines(
    node: u32,
    compute: impl FnOnce(&mut Vec<crate::layout::inline::MeasuredLine>) -> Result<(), String>,
) -> SharedLines {
    MEASURED.with_borrow_mut(|(lines, _)| {
        if let Err(error) = compute(lines) {
            log::error!("cannot break lines of {:?}: {}", node, error);
            lines.clear();
        }
        SharedLines::new(lines)
    })
}

/// The ways to break a paragraph from the break `from` (the start of the paragraph if there is none)
/// to its end, for a line width: the lines of [`lines_from`], and, if `extra` is not 0, the
/// breakings with the least demerits for the numbers of lines that are up to `extra` fewer and
/// more than the paragraph has when it is broken from the break, in the order of their number
/// of lines. They are broken from the start state of the cut, so the rest of a paragraph after a cut
/// has variants of its own, and not those of the whole paragraph.
#[allow(clippy::too_many_arguments)]
pub(super) fn variants_from(
    cache: &mut LineCache,
    ifc: InlineView<'_>,
    node: u32,
    from: Option<LineCut>,
    line_width: PixelLength,
    indent: PixelLength,
    extra: u32,
    text_runs: &ReadStorage<TextRun>,
    intrinsic_sizes: &WriteStorage<IntrinsicSize>,
    aligns: &ReadStorage<crate::layout::components::VerticalAlignment>,
) -> Vec<SharedLines> {
    let first = lines_from(
        cache,
        ifc,
        node,
        from,
        line_width,
        indent,
        text_runs,
        intrinsic_sizes,
        aligns,
    );
    if extra == 0 {
        return vec![first];
    }
    let (start, fitness, indent) = match from {
        Some(from) => (from.at, from.fitness, PixelLength(0.0)),
        None => (0, umbruch_paginate::paragraph::LineStart::DECENT, indent),
    };
    let mut others = MEASURED.with_borrow_mut(|(lines, ends)| {
        lines.clear();
        ends.clear();
        if let Err(error) = ifc.compute_variants_into(
            start,
            fitness,
            None,
            extra,
            line_width,
            indent,
            text_runs,
            intrinsic_sizes,
            aligns,
            lines,
            Some(ends),
        ) {
            log::error!("cannot break lines of {:?}: {}", node, error);
            return vec![];
        }
        // (the breakings share one slice of lines)
        let shared: Rc<[crate::layout::inline::MeasuredLine]> = Rc::from(&lines[..]);
        let mut others = Vec::with_capacity(ends.len());
        let mut start = 0;
        for &end in ends.iter() {
            // (a breaking of the number of lines of the first is the first, or one of equal
            // demerits)
            if end > start && end - start != first.len() {
                others.push(SharedLines {
                    lines: shared.clone(),
                    start,
                    end,
                });
            }
            start = end;
        }
        others
    });
    others.sort_by_key(|lines| lines.len());
    let mut variants = vec![first];
    variants.extend(others);
    variants
}

/// The lines of a paragraph that are on a page: all of them if the page has the whole paragraph,
/// and else the lines from the cut where the page starts in the paragraph to the cut where it
/// ends (`cut`: where the paragraph is cut by the page).
#[allow(clippy::too_many_arguments)]
pub(super) fn lines_between(
    cache: &mut LineCache,
    ifc: InlineView<'_>,
    node: u32,
    cut: Option<(Option<umbruch_paginate::Cut>, Option<umbruch_paginate::Cut>)>,
    variant: (usize, u32),
    line_width: PixelLength,
    indent: PixelLength,
    text_runs: &ReadStorage<TextRun>,
    intrinsic_sizes: &WriteStorage<IntrinsicSize>,
    aligns: &ReadStorage<crate::layout::components::VerticalAlignment>,
) -> Vec<crate::layout::inline::MeasuredLine> {
    // the lines to the end of the paragraph, from the cut where the page starts in it: in the way
    // that the page chose, which is a number in the list of the ways to break it
    let from_start = |cache: &mut LineCache, from: Option<LineCut>| {
        let (way, extra) = variant;
        if way > 0 {
            if let Some(lines) = variants_from(
                cache,
                ifc,
                node,
                from,
                line_width,
                indent,
                extra,
                text_runs,
                intrinsic_sizes,
                aligns,
            )
            .get(way)
            {
                return lines.clone();
            }
        }
        lines_from(
            cache,
            ifc,
            node,
            from,
            line_width,
            indent,
            text_runs,
            intrinsic_sizes,
            aligns,
        )
    };
    let Some((from, to)) = cut else {
        return from_start(cache, None).to_vec();
    };
    let from = from.map(LineCut::of);
    let lines = from_start(cache, from);
    match to {
        None => lines.to_vec(),
        Some(to) => lines_until(
            &lines,
            ifc,
            from,
            LineCut::of(to),
            line_width,
            indent,
            text_runs,
            intrinsic_sizes,
            aligns,
        ),
    }
}

/// The lines of a part of a paragraph that ends at the break `to`, which is any place where
/// the paragraph can be broken, from the break `from` (the start of the paragraph if there is
/// none). `lines` are the lines from `from` to the end of the paragraph. A line of them that ends at
/// `to` ends the part, and the lines before it are the part. If there is none, the part is broken
/// for itself: its last line ends at `to` and is a line like the others.
#[allow(clippy::too_many_arguments)]
pub(super) fn lines_until(
    lines: &[crate::layout::inline::MeasuredLine],
    ifc: InlineView<'_>,
    from: Option<LineCut>,
    to: LineCut,
    line_width: PixelLength,
    indent: PixelLength,
    text_runs: &ReadStorage<TextRun>,
    intrinsic_sizes: &WriteStorage<IntrinsicSize>,
    aligns: &ReadStorage<crate::layout::components::VerticalAlignment>,
) -> Vec<crate::layout::inline::MeasuredLine> {
    if let Some(index) = lines.iter().position(|line| line.to_break == to.at) {
        return lines[..=index].to_vec();
    }
    let (start, fitness, indent) = match from {
        Some(from) => (from.at, from.fitness, PixelLength(0.0)),
        None => (0, umbruch_paginate::paragraph::LineStart::DECENT, indent),
    };
    ifc.compute_lines_from(
        start,
        fitness,
        Some(to.at),
        line_width,
        indent,
        text_runs,
        intrinsic_sizes,
        aligns,
    )
    .unwrap_or_else(|error| {
        log::error!("cannot break lines of a part of a paragraph: {}", error);
        vec![]
    })
}

/// The lines of a paragraph from the break `from` (the start of the paragraph if there is none)
/// to its end, for a line width. The lines of the paragraph that follow a break that ends a line of
/// the paragraph in the same width are the lines that the whole paragraph has: they do not
/// depend on how the paragraph got to the break. Otherwise the rest of the paragraph is broken
/// for the width of the page.
#[allow(clippy::too_many_arguments)]
pub(super) fn lines_from(
    cache: &mut LineCache,
    ifc: InlineView<'_>,
    node: u32,
    from: Option<LineCut>,
    line_width: PixelLength,
    indent: PixelLength,
    text_runs: &ReadStorage<TextRun>,
    intrinsic_sizes: &WriteStorage<IntrinsicSize>,
    aligns: &ReadStorage<crate::layout::components::VerticalAlignment>,
) -> SharedLines {
    // (the lines of a paragraph that goes around floats are not those of one that does not)
    let shape_key = {
        use std::hash::{Hash, Hasher};
        let mut hasher = rustc_hash::FxHasher::default();
        for shape in &ifc.shape {
            shape.offset.hash(&mut hasher);
            shape.reduction.hash(&mut hasher);
        }
        hasher.finish() as u32
    };
    // (the width in 1/1024 px: the page and Taffy add up the width of the same box in other
    // orders, and get widths that are a rounding apart, which break the lines the same)
    let width_key = (line_width.to_px() * 1024.0).round() as i32 as u32;
    let key = (
        node,
        from,
        u64::from(width_key) | (u64::from(shape_key) << 32),
    );
    if let Some(lines) = cache.get(&key) {
        return lines.clone();
    }
    let lines = match from {
        None => measured_lines(node, |lines| {
            ifc.compute_lines_into(
                0,
                umbruch_paginate::paragraph::LineStart::DECENT,
                None,
                line_width,
                indent,
                text_runs,
                intrinsic_sizes,
                aligns,
                lines,
            )
        }),
        Some(from) => {
            let whole = lines_from(
                cache,
                ifc,
                node,
                None,
                line_width,
                indent,
                text_runs,
                intrinsic_sizes,
                aligns,
            );
            // (the lines after a line of the whole paragraph that ends there and fits the same way
            // are those of the whole paragraph; after one that fits another way, the rest is
            // broken for the line in front)
            match whole
                .iter()
                .position(|line| line.to_break == from.at && line.fitness == from.fitness)
            {
                Some(index) => {
                    let lines = whole.after(index + 1);
                    cache.insert(key, lines.clone());
                    return lines;
                }
                None => measured_lines(node, |lines| {
                    ifc.compute_lines_into(
                        from.at,
                        from.fitness,
                        None,
                        line_width,
                        PixelLength(0.0),
                        text_runs,
                        intrinsic_sizes,
                        aligns,
                        lines,
                    )
                }),
            }
        }
    };
    cache.insert(key, lines.clone());
    lines
}

/// The input of the layout of an orthogonal flow, seen from the flow itself: the axes turned
/// around.
fn transpose_input(inputs: LayoutInput) -> LayoutInput {
    fn swap<T>(size: Size<T>) -> Size<T> {
        Size {
            width: size.height,
            height: size.width,
        }
    }
    LayoutInput {
        run_mode: inputs.run_mode,
        sizing_mode: inputs.sizing_mode,
        axis: match inputs.axis {
            RequestedAxis::Horizontal => RequestedAxis::Vertical,
            RequestedAxis::Vertical => RequestedAxis::Horizontal,
            RequestedAxis::Both => RequestedAxis::Both,
        },
        known_dimensions: swap(inputs.known_dimensions),
        known_dimensions_are_definite: swap(inputs.known_dimensions_are_definite),
        parent_size: swap(inputs.parent_size),
        available_space: swap(inputs.available_space),
        // an orthogonal flow is a formatting context of its own: nothing collapses through it
        vertical_margins_are_collapsible: Line::FALSE,
    }
}

/// The result of the layout of an orthogonal flow, seen from its parent.
fn transpose_output(output: &mut LayoutOutput) {
    output.size = Size {
        width: output.size.height,
        height: output.size.width,
    };
    // the baselines and the margins are in the axes of the flow
    output.baselines = Baselines::NONE;
    output.top_margin = taffy::CollapsibleMarginSet::ZERO;
    output.bottom_margin = taffy::CollapsibleMarginSet::ZERO;
    output.margins_can_collapse_through = false;
}

// --- Taffy traits ---

#[derive(Clone, Copy)]
pub(super) enum SiblingLinks<'a, 'w> {
    Css(&'a Hierarchy<'w>),
    Taffy(&'a WriteHierarchy<'w, TaffyHierarchy>),
}

impl SiblingLinks<'_, '_> {
    fn next(self, child: Entity) -> Option<Entity> {
        match self {
            Self::Css(tree) => tree.child(child)?.next_sibling(),
            Self::Taffy(tree) => tree.child(child)?.next_sibling(),
        }
    }

    fn previous(self, child: Entity) -> Option<Entity> {
        match self {
            Self::Css(tree) => tree.child(child)?.previous_sibling(),
            Self::Taffy(tree) => tree.child(child)?.previous_sibling(),
        }
    }
}

pub(super) enum ChildIter<'a, 'w> {
    Slice(std::slice::Iter<'a, NodeId>),
    Ecs {
        links: SiblingLinks<'a, 'w>,
        front: Option<Entity>,
        back: Option<Entity>,
    },
}

impl ChildIter<'_, '_> {
    pub(super) fn empty() -> Self {
        Self::Slice([].iter())
    }

    /// Keeps the range between the leading and trailing children outside the page.
    pub(super) fn trim(
        mut self,
        before: impl Fn(NodeId) -> bool,
        after: impl Fn(NodeId) -> bool,
    ) -> Self {
        match &mut self {
            Self::Slice(iter) => {
                let nodes = iter.as_slice();
                let start = nodes.partition_point(|&id| before(id));
                let end = nodes.partition_point(|&id| !after(id)).max(start);
                *iter = nodes[start..end].iter();
            }
            Self::Ecs { .. } => {
                while matches!(&self, Self::Ecs { front: Some(first), .. } if before(node_id(*first)))
                {
                    self.next();
                }
                while matches!(&self, Self::Ecs { back: Some(last), .. } if after(node_id(*last))) {
                    self.next_back();
                }
            }
        }
        self
    }
}

impl Iterator for ChildIter<'_, '_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        match self {
            Self::Slice(iter) => iter.next().copied(),
            Self::Ecs { links, front, back } => {
                let child = (*front)?;
                if *front == *back {
                    *front = None;
                    *back = None;
                } else {
                    *front = links.next(child);
                }
                Some(node_id(child))
            }
        }
    }
}

impl DoubleEndedIterator for ChildIter<'_, '_> {
    fn next_back(&mut self) -> Option<NodeId> {
        match self {
            Self::Slice(iter) => iter.next_back().copied(),
            Self::Ecs { links, front, back } => {
                let child = (*back)?;
                if *front == *back {
                    *front = None;
                    *back = None;
                } else {
                    *back = links.previous(child);
                }
                Some(node_id(child))
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ChildCursor {
    range: Option<(u32, u32)>,
    index: usize,
    entity: Entity,
    last: Entity,
}

impl<'w> TraversePartialTree for UmbruchTree<'_, 'w> {
    type ChildIter<'t>
        = ChildIter<'t, 'w>
    where
        Self: 't;

    fn child_ids(&self, parent: NodeId) -> Self::ChildIter<'_> {
        self.window_children(parent)
    }

    fn child_count(&self, parent: NodeId) -> usize {
        match self.window_children(parent) {
            ChildIter::Slice(children) => children.len(),
            _ if self.child_window_range(parent).is_none() => self.nodes.child_count(parent),
            children => children.count(),
        }
    }

    fn get_child_id(&self, parent: NodeId, index: usize) -> NodeId {
        let node = self.node(parent);
        if !self.shows_children(parent) {
            return self
                .window_children(parent)
                .nth(index)
                .expect("child index out of bounds");
        }

        // Taffy requests children by index in some inner loops. Advance through the sibling
        // links across consecutive requests without scanning from the start for every child.
        let range = self.child_window_range(parent);
        let mut cursor = match node.child_cursor.get() {
            Some(cursor) if cursor.range == range && cursor.index <= index => cursor,
            _ => match self.window_children(parent) {
                ChildIter::Slice(mut children) => {
                    return *children.nth(index).expect("child index out of bounds");
                }
                ChildIter::Ecs {
                    front: Some(entity),
                    back: Some(last),
                    ..
                } => ChildCursor {
                    range,
                    index: 0,
                    entity,
                    last,
                },
                ChildIter::Ecs { .. } => panic!("child index out of bounds"),
            },
        };
        let links = self.nodes.sibling_links(parent);
        while cursor.index < index {
            assert_ne!(cursor.entity, cursor.last, "child index out of bounds");
            cursor.entity = links
                .next(cursor.entity)
                .expect("child index out of bounds");
            cursor.index += 1;
        }
        node.child_cursor.set(Some(cursor));
        node_id(cursor.entity)
    }
}

impl TraverseTree for UmbruchTree<'_, '_> {}

impl LayoutPartialTree for UmbruchTree<'_, '_> {
    type CoreContainerStyle<'t>
        = &'t taffy::Style
    where
        Self: 't;
    type CustomIdent = String;

    fn get_core_container_style(&self, id: NodeId) -> Self::CoreContainerStyle<'_> {
        self.active_style(id)
    }

    fn resolve_calc_value(&self, val: taffy::CalcHandle, basis: f32) -> f32 {
        calc(val, basis)
    }

    fn set_unrounded_layout(&mut self, id: NodeId, layout: &Layout) {
        self.node_mut(id).layout = *layout;
    }

    fn compute_child_layout(&mut self, id: NodeId, inputs: LayoutInput) -> LayoutOutput {
        self.compute_node_layout(id, inputs, None)
    }
}

impl UmbruchTree<'_, '_> {
    fn compute_node_layout(
        &mut self,
        id: NodeId,
        mut inputs: LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        if self.node(id).style.display == taffy::Display::None {
            return compute_hidden_layout(self, id);
        }
        if self.node(id).table_cell_height_is_indefinite {
            inputs.known_dimensions_are_definite.height = false;
        }
        compute_cached_layout(self, id, inputs, |tree, id, inputs| {
            // A container with columns is a leaf, as wide as a block and as high as its columns
            // (the one that is laid out as a plain block is the question about its content).
            if tree.node(id).columns.is_some() && tree.plain_root != Some(id) {
                return tree.compute_columns_layout(id, inputs);
            }
            // An orthogonal flow is laid out in its own axes: its parent's available space is
            // turned around, and so is the result.
            let orthogonal = tree.node(id).orthogonal;
            let inputs = if orthogonal {
                transpose_input(inputs)
            } else {
                inputs
            };
            let mut output = match tree.node(id).content {
                Content::Blocks => {
                    let output = match tree.node(id).style.display {
                        taffy::Display::Flex | taffy::Display::Grid => {
                            let mut output = if tree.node(id).style.display == taffy::Display::Flex
                            {
                                compute_flexbox_layout(tree, id, inputs)
                            } else {
                                compute_grid_layout(tree, id, inputs)
                            };
                            // a grid or flex container that the window cuts is as high as its part
                            if inputs.run_mode == RunMode::PerformLayout && tree.node(id).windowed {
                                if let Some(window) = &tree.window {
                                    let node = tree.node(id);
                                    if let Some(part) = super::window::row_part(window, node, id) {
                                        output.size.height = part.height;
                                    }
                                }
                            }
                            output
                        }
                        taffy::Display::Block if !orthogonal => {
                            let bfc_root = block_ctx.is_none();
                            let mut output = compute_block_layout(tree, id, inputs, block_ctx);
                            // the lines beside floats depend on where Taffy has placed them,
                            // and the placement on the lines: lay out again until they agree
                            if bfc_root
                                && tree.side_floats
                                && inputs.run_mode == RunMode::PerformLayout
                            {
                                for pass in 0..MAX_FLOAT_PASSES {
                                    if !tree.refine_float_shapes(id, pass == 0) {
                                        break;
                                    }
                                    output = compute_block_layout(tree, id, inputs, None);
                                }
                            }
                            output
                        }
                        _ => compute_block_layout(tree, id, inputs, None),
                    };
                    if inputs.run_mode == RunMode::PerformLayout {
                        tree.mirror_children(id, output.size.width, inputs.parent_size.width);
                    }
                    output
                }
                Content::Inline => tree.compute_inline_layout(id, inputs),
                Content::Replaced => tree.compute_replaced_layout(id, inputs),
                Content::Table => {
                    let mut output = tree.compute_table_layout(id, inputs);
                    // a table that the window cuts is as high as its part in the window
                    if inputs.run_mode == RunMode::PerformLayout && tree.node(id).windowed {
                        if let Some(window) = &tree.window {
                            let node = tree.node(id);
                            if node.span.as_ref().is_some_and(|span| !span.kids.is_empty()) {
                                let (top, bottom) = super::window::table_fragment(
                                    &tree.nodes,
                                    window,
                                    node,
                                    output.size.height,
                                );
                                output.size.height = bottom - top;
                                // the header rows that the page repeats at the top of the part
                                // of the table push down what follows it
                                if let Some(header) = tree.repeated_header(id) {
                                    let span = tree.node(header).span.as_ref();
                                    let height = tree.node(header).layout.size.height;
                                    if span.is_some_and(|span| window.start > span.end)
                                        && window.open_at_start(
                                            node.span.as_ref().expect("a table has a span"),
                                        )
                                        && f64::from(height) * 4.0
                                            <= f64::from(tree.page_block_size)
                                    {
                                        output.size.height += height;
                                    }
                                }
                            }
                        }
                    }
                    output
                }
            };
            // lay out the out-of-flow boxes this node is the containing block of
            if inputs.run_mode == RunMode::PerformLayout {
                compute_oof_layout(tree, id, &mut output);
                tree.mirror_hoisted(id, output.size.width);
            }
            if orthogonal {
                transpose_output(&mut output);
            }
            output
        })
    }
}

impl LayoutContainingBlock for UmbruchTree<'_, '_> {
    type OofItemStyle<'t>
        = &'t taffy::Style
    where
        Self: 't;

    fn get_oof_item_style(&self, id: NodeId) -> Self::OofItemStyle<'_> {
        self.item_style(id)
    }

    fn get_detailed_layout_info(&self, id: NodeId) -> &taffy::DetailedLayoutInfo<String> {
        &self.node(id).detailed
    }

    fn clear_hoisted_children(&mut self, id: NodeId) {
        self.node_mut(id).hoisted.clear();
    }

    fn add_hoisted_children(&mut self, id: NodeId, hoisted: &[NodeId]) {
        self.node_mut(id).hoisted.extend_from_slice(hoisted);
    }
}

impl CacheTree for UmbruchTree<'_, '_> {
    fn cache_get(&self, id: NodeId, input: &LayoutInput) -> Option<LayoutOutput> {
        // (what is laid out for a window is not what the cache has been filled with, and a
        // container with columns lays out its columns whenever it is asked for a layout)
        let node = self.node(id);
        if node.windowed || node.columns.is_some() {
            return None;
        }
        node.cache.get(input)
    }

    fn cache_store(&mut self, id: NodeId, input: &LayoutInput, output: LayoutOutput) {
        let node = self.node_mut(id);
        if !node.windowed && node.columns.is_none() {
            node.cache.store(input, output)
        }
    }

    fn cache_clear(&mut self, id: NodeId) {
        self.node_mut(id).cache.clear();
    }
}

impl LayoutBlockContainer for UmbruchTree<'_, '_> {
    type BlockContainerStyle<'t>
        = &'t taffy::Style
    where
        Self: 't;
    type BlockItemStyle<'t>
        = &'t taffy::Style
    where
        Self: 't;

    fn get_block_container_style(&self, id: NodeId) -> Self::BlockContainerStyle<'_> {
        self.active_style(id)
    }

    fn get_block_child_style(&self, id: NodeId) -> Self::BlockItemStyle<'_> {
        self.item_style(id)
    }

    fn compute_block_child_layout(
        &mut self,
        id: NodeId,
        inputs: LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        // A block in the parent's formatting context can collapse margins through its children.
        self.compute_node_layout(id, inputs, block_ctx)
    }
}

impl LayoutFlexboxContainer for UmbruchTree<'_, '_> {
    type FlexboxContainerStyle<'t>
        = &'t taffy::Style
    where
        Self: 't;
    type FlexboxItemStyle<'t>
        = &'t taffy::Style
    where
        Self: 't;

    fn get_flexbox_container_style(&self, id: NodeId) -> Self::FlexboxContainerStyle<'_> {
        self.active_style(id)
    }

    fn get_flexbox_child_style(&self, id: NodeId) -> Self::FlexboxItemStyle<'_> {
        self.item_style(id)
    }
}

impl LayoutGridContainer for UmbruchTree<'_, '_> {
    type GridContainerStyle<'t>
        = &'t taffy::Style
    where
        Self: 't;
    type GridItemStyle<'t>
        = &'t taffy::Style
    where
        Self: 't;

    fn get_grid_container_style(&self, id: NodeId) -> Self::GridContainerStyle<'_> {
        self.active_style(id)
    }

    fn get_grid_child_style(&self, id: NodeId) -> Self::GridItemStyle<'_> {
        self.item_style(id)
    }

    fn set_detailed_grid_info(&mut self, id: NodeId, info: DetailedGridInfo<String>) {
        let node = self.node_mut(id);
        node.grid_tracks = Some(GridTracks {
            rows: info.rows.positions.clone(),
            columns: info.columns.positions.clone(),
        });
        node.detailed = taffy::DetailedLayoutInfo::Grid(Box::new(info));
    }
}

/// Whether a node is taken out of the flow.
pub(super) fn node_is_out_of_flow(tree: &UmbruchTree, id: NodeId) -> bool {
    tree.computed_values
        .get(tree.node(id).entity)
        .is_some_and(is_out_of_flow)
}

#[cfg(test)]
#[test]
fn node_id_distinguishes_reused_entity_indices() {
    use specs::{Builder, World, WorldExt};

    let mut world = World::new();
    let original = world.create_entity().build();
    let original_id = node_id(original);
    world.delete_entity(original).unwrap();
    let replacement = world.create_entity().build();
    let replacement_id = node_id(replacement);

    assert_eq!(original.id(), replacement.id());
    assert_ne!(original.r#gen(), replacement.r#gen());
    assert_ne!(original_id, replacement_id);
    assert_eq!(u64::from(replacement_id) as u32, replacement.id());
    assert_eq!(
        u64::from(replacement_id) >> 32,
        replacement.r#gen().id() as u64
    );
}

#[cfg(test)]
mod line_cut_tests {
    use super::LineCut;

    #[test]
    fn a_cut_keeps_the_break_and_the_fitness_of_the_line() {
        for at in [0usize, 1, 7, 1000, 1 << 20] {
            for fitness in 0..4u8 {
                assert_eq!(
                    LineCut::of(LineCut { at, fitness }.cut()),
                    LineCut { at, fitness }
                );
            }
        }
    }

    #[test]
    fn the_cuts_of_a_paragraph_are_in_the_order_of_the_paragraph() {
        // the break decides, and the fitness only where the break is the same
        let cut = |at, fitness| LineCut { at, fitness }.cut();
        assert!(cut(3, 3) < cut(4, 0));
        assert!(cut(3, 0) < cut(3, 2));
        assert_ne!(cut(3, 1), cut(3, 2));
    }
}
