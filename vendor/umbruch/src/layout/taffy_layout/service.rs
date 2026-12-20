//! The layout service: answers the questions of the pagination kernel.
//!
//! For a width of a page it lays out the whole box tree once, as a galley, and reads the extents
//! of the boxes and gaps of the flow from it (see [`super::flow`]). The lines of a paragraph are
//! what the line breaker makes of the paragraph for the width that the galley gave it, and of
//! the rest of it for the width of a page that continues it. Both are cached by the width that
//! was asked for. There are no width classes.
//!
//! A box that is laid out for a width of its own (a column, a table on a page of another width) is
//! asked for as a subtree ([`super::subtree`]): the box is laid out alone with a definite width
//! of its content box, and the extents and the lines inside it are read from that layout. The
//! answers are cached by the box and the width.
//!
//! The pages themselves are not laid out from the galleys. Once the pages are chosen, every page
//! is laid out for its own width and height ([`super::window`]).

use super::flow::{Anchor, Flow};
use super::tree::{LineCut, UmbruchTree, lines_from, lines_until, variants_from};
use crate::layout::inline::{InlineFormattingContext, InlineView};
use crate::style::properties::computed::PixelLength;
use rustc_hash::FxHashMap as HashMap;
use std::rc::Rc;
use taffy::geometry::Size;
use taffy::style::AvailableSpace;
use taffy::tree::NodeId;
use umbruch_paginate::{
    BoxRef, ContainerCut, Cut, FootnoteCall, FootnotePart, FootnotePolicy, Fragment, Item, Kernel,
    LayoutService, NodeRef, PageSpec, PageTable, ParId, ParLine, Position, Problem,
};

/// The document laid out for one width of a page.
struct Galley {
    root_margin: (f32, f32),
    /// The extents of the boxes and gaps of the flow.
    extents: Vec<f64>,
    /// The width and the indent that the lines of every paragraph were broken for.
    lines: HashMap<NodeId, (f32, f32)>,
    /// The containers that are split over pages.
    containers: HashMap<NodeId, ContainerEdges>,
    /// Where the rows that may be split over pages can be cut.
    rows: HashMap<NodeId, Rc<super::rows::RowCuts>>,
}

/// What a container that is split over pages is in a galley: the width of its content box, and the
/// padding and the border at its top and at its bottom.
#[derive(Debug, Clone, Copy)]
struct ContainerEdges {
    width: f32,
    top: f32,
    bottom: f32,
}

/// A box laid out for one width of its content box.
struct Subtree {
    /// The block size of the content box of the root.
    content_extent: f64,
    /// The extents of the boxes and gaps of the flow inside the box.
    extents: HashMap<u32, f64>,
    /// The width and the indent that the lines of the paragraphs inside the box were broken for.
    lines: HashMap<NodeId, (f32, f32)>,
    /// The inline contexts of the paragraphs with `inline-block` boxes inside the box, as the
    /// boxes were sized for this width.
    inline_contexts: HashMap<NodeId, crate::layout::inline::ParagraphCopy>,
}

type NoteCuts = Rc<[(FootnotePart, bool)]>;

pub(super) struct TreeService<'t, 'a, 'w> {
    pub tree: &'t mut UmbruchTree<'a, 'w>,
    pub flow: &'t Flow,
    /// The height of the initial containing block of a galley.
    pub icb_height: f32,
    galleys: HashMap<u32, Rc<Galley>>,
    lines: HashMap<(u32, Option<u32>, u32), Rc<[ParLine]>>,
    /// The ways to break a paragraph, by the paragraph, the cut, the width and how many lines
    /// more or fewer are asked for.
    variants: HashMap<(u32, Option<u32>, u32, u32), Vec<Rc<[ParLine]>>>,
    /// By the root and the content width that were asked for.
    subtrees: HashMap<(u32, u32), Rc<Subtree>>,
    subtree_lines: HashMap<(u32, u32, Option<u32>, u32), Rc<[ParLine]>>,
    subtree_variants: HashMap<(u32, u32, Option<u32>, u32, u32), Vec<Rc<[ParLine]>>>,
    /// Footnotes by paragraph, in call order. Each call belongs to the line that reaches
    /// its first character, regardless of which line breaking was chosen.
    footnotes: HashMap<ParId, Vec<(usize, FootnoteCall)>>,
    /// The calls of the footnotes in the text of a box (its entity), by the break point in front of
    /// them. The calls of the paragraphs of the flow are in `footnotes`, too.
    node_calls: HashMap<u32, Vec<(usize, FootnoteCall)>>,
    note_flows: HashMap<BoxRef, Rc<Flow>>,
    note_galleys: HashMap<(BoxRef, u32), Rc<Galley>>,
    note_cuts: HashMap<(BoxRef, u32, Position), NoteCuts>,
    /// The extent of a float on a page, by the float and the width of the page.
    floats: HashMap<(u32, u32), f64>,
    /// By the container, where the fragment starts, the width of the page and the height that is
    /// left on it.
    fragments: HashMap<(u32, Option<ContainerCut>, u32, u64), Rc<[Fragment]>>,
}

impl<'t, 'a, 'w> TreeService<'t, 'a, 'w> {
    /// The extent of a line of the first paragraph of a container with columns: by how much the
    /// room of a fragment is made less to find the fragments that end earlier. 0 if it has none.
    fn line_step(&mut self, container: NodeId, content_width: f32) -> f64 {
        let (_, width, _) = self.tree.column_geometry(container, content_width);
        let paragraph = self
            .tree
            .node(container)
            .columns
            .as_ref()
            .and_then(|columns| columns.inner.as_ref())
            .and_then(|inner| {
                inner.items.iter().find_map(|item| match item {
                    umbruch_paginate::Item::Paragraph { id, .. } => Some(*id),
                    _ => None,
                })
            });
        let Some(paragraph) = paragraph else {
            return 0.0;
        };
        let root = self.tree.nodes.box_ref(container);
        let lines = LayoutService::lines_in(self, root, paragraph, None, width);
        lines.first().map_or(0.0, |line| line.extent)
    }

    pub fn new(tree: &'t mut UmbruchTree<'a, 'w>, flow: &'t Flow, icb_height: f32) -> Self {
        TreeService {
            tree,
            flow,
            icb_height,
            galleys: HashMap::default(),
            lines: HashMap::default(),
            variants: HashMap::default(),
            subtrees: HashMap::default(),
            subtree_lines: HashMap::default(),
            subtree_variants: HashMap::default(),
            fragments: HashMap::default(),
            floats: HashMap::default(),
            footnotes: HashMap::default(),
            node_calls: HashMap::default(),
            note_flows: HashMap::default(),
            note_galleys: HashMap::default(),
            note_cuts: HashMap::default(),
        }
    }

    pub fn set_footnotes(&mut self, notes: Vec<(specs::Entity, BoxRef)>) {
        if notes.is_empty() {
            return;
        }
        for &(_, note) in &notes {
            let node = self.tree.nodes.id_for_box(note);
            let flow = super::flow::extract_note(self.tree, node);
            self.note_flows.insert(note, Rc::new(flow));
        }
        let mut notes: HashMap<_, _> = notes.into_iter().collect();
        // (the text of any box: the cells of a table have no paragraph of the flow)
        let ids: Vec<_> = self.tree.nodes.iter().map(|node| node.entity).collect();
        for entity in ids {
            if notes.is_empty() {
                break;
            }
            let Some(ifc) = self.tree.inline_ctxs.get(entity) else {
                continue;
            };
            let calls: Vec<_> = ifc
                .elements
                .iter()
                .enumerate()
                .filter_map(|(index, call)| notes.remove(call).map(|body| (index, body)))
                .collect();
            if calls.is_empty() {
                continue;
            }

            // Match source positions rather than line numbers. A break at byte zero of the
            // call is in front of it. A break after the first character is behind it.
            let positions: Vec<_> = ifc
                .view(self.tree.break_points)
                .break_points
                .iter()
                .map(|point| (point.element as usize, point.char_index))
                .collect();
            let anchors = calls
                .into_iter()
                .map(|(index, body)| {
                    let after_call = positions.partition_point(|&position| position <= (index, 0));
                    use crate::style::properties::specified::FootnotePolicy as CssPolicy;
                    let node = self.tree.node(self.tree.nodes.id_for_box(body));
                    let policy = self
                        .tree
                        .computed_values
                        .get(node.entity)
                        .map_or(CssPolicy::Auto, |style| style.page.footnote_policy);
                    let policy = match policy {
                        CssPolicy::Auto => FootnotePolicy::Auto,
                        CssPolicy::Line => FootnotePolicy::Line,
                        CssPolicy::Block => FootnotePolicy::Block,
                    };
                    (after_call, FootnoteCall { note: body, policy })
                })
                .collect();
            self.node_calls.insert(entity.id(), anchors);
        }
        for (par, &id) in self.flow.paragraphs.iter().enumerate() {
            if let Some(anchors) = self.node_calls.get(&self.tree.node(id).entity.id()) {
                self.footnotes.insert(ParId(par as u32), anchors.clone());
            }
        }
    }

    /// The calls of the footnotes in a box and its descendants, in the order of the document.
    fn subtree_calls(&self, id: NodeId, found: &mut Vec<FootnoteCall>) {
        if let Some(calls) = self.node_calls.get(&self.tree.node(id).entity.id()) {
            found.extend(calls.iter().map(|&(_, call)| call));
        }
        for child in self.tree.nodes.children(id) {
            self.subtree_calls(child, found);
        }
    }

    fn subtree_calls_of(&self, leaf: Option<NodeId>, found: &mut Vec<FootnoteCall>) {
        if let Some(id) = leaf {
            self.subtree_calls(id, found);
        }
    }

    /// The calls of the footnotes in the fragment of a row of a table or of a grid, which is cut
    /// in the offsets `from` and `to` (the pieces of its cells that end in between are on it).
    fn row_footnote_calls(
        &mut self,
        row: NodeId,
        from: Option<ContainerCut>,
        to: Option<ContainerCut>,
        page_inline: f32,
    ) -> Vec<FootnoteCall> {
        let Some(cuts) = self.galley(page_inline).rows.get(&row).cloned() else {
            return vec![];
        };
        let (start, end) = (
            from.map_or(0, |cut| cut.item as u32),
            to.map_or(cuts.height, |cut| cut.item as u32),
        );
        let mut found = vec![];
        for cell in &cuts.cells {
            let first = cell.units.partition_point(|&(_, bottom)| bottom <= start);
            let last = cell.units.partition_point(|&(_, bottom)| bottom <= end);
            // (the end of the row has everything that is left)
            let last = if to.is_none() { cell.units.len() } else { last };
            // where the lines of a paragraph that are on the fragment start: after the line before
            let mut before = std::collections::HashMap::<u32, usize>::new();
            for (index, mark) in cell.marks.iter().enumerate() {
                if mark.paragraph != 0 {
                    let previous = before.get(&mark.paragraph).copied().unwrap_or(0);
                    before.insert(mark.paragraph, mark.to_break as usize);
                    if index < first || index >= last {
                        continue;
                    }
                    if let Some(calls) = self.node_calls.get(&(mark.paragraph - 1)) {
                        let to_break = mark.to_break as usize;
                        let last_line = mark.index + 1 == mark.count;
                        found.extend(
                            calls
                                .iter()
                                .filter(|&&(after_call, _)| {
                                    (after_call > previous || (mark.index == 0 && after_call == 0))
                                        && (after_call <= to_break || last_line)
                                })
                                .map(|&(_, call)| call),
                        );
                    }
                } else if mark.whole != 0 && index >= first && index < last {
                    self.subtree_calls_of(self.node_of_entity(mark.whole - 1), &mut found);
                }
            }
        }
        found
    }

    /// The box of an entity (its number).
    fn node_of_entity(&self, entity: u32) -> Option<NodeId> {
        self.tree
            .nodes
            .iter()
            .find(|node| node.entity.id() == entity)
            .map(|node| super::tree::node_id(node.entity))
    }

    /// The calls of the footnotes that are in the box of an item of a flow that is one piece (a
    /// row of a table).
    fn calls_of_leaf(&self, leaf: Option<NodeId>) -> Vec<FootnoteCall> {
        let mut found = vec![];
        if let (false, Some(id)) = (self.node_calls.is_empty(), leaf) {
            self.subtree_calls(id, &mut found);
        }
        found
    }

    pub fn note_window(
        &self,
        fragment: umbruch_paginate::FootnoteFragment,
        inline: f32,
    ) -> super::Window {
        let flow = &self.note_flows[&fragment.note];
        super::paginate::window(
            &flow.items,
            &flow.leaves,
            umbruch_paginate::BreakLevel::Page,
            None,
            fragment.start,
            fragment
                .part
                .end
                .unwrap_or(Position::Item(flow.items.len())),
            |item| match flow.items[item] {
                Item::Gap { node } => {
                    self.note_galleys[&(fragment.note, inline.to_bits())].extents[node.0 as usize]
                        as f32
                }
                _ => 0.0,
            },
        )
    }

    fn note_cuts(&mut self, note: BoxRef, start: Position, inline: f32) -> NoteCuts {
        let width = inline.to_bits();
        if let Some(cuts) = self.note_cuts.get(&(note, width, start)) {
            return cuts.clone();
        }
        let flow = self.note_flows[&note].clone();
        let mut service = TreeService::new(self.tree, &flow, self.icb_height);
        let galley = if let Some(galley) = self.note_galleys.get(&(note, width)) {
            service.galleys.insert(width, galley.clone());
            galley.clone()
        } else {
            // Clear previous widths and fragments before measuring this footnote as a whole.
            service
                .tree
                .layout_float(flow.root, inline, self.icb_height);
            let galley = service.galley(inline);
            self.note_galleys.insert((note, width), galley.clone());
            galley
        };
        let pages = PageTable::uniform(PageSpec {
            inline_size: inline,
            block_size: f32::INFINITY,
        });
        let problem = Problem::new(pages, flow.items.clone())
            .starting_at(start)
            .with_page_limit(1)
            .as_fragment();
        let mut kernel = Kernel::new(&problem, &mut service);
        let (top, bottom) = galley.root_margin;
        kernel.candidates(&kernel.first_page());
        let cuts: NoteCuts = kernel
            .listed()
            .iter()
            .map(|&fill| {
                let end = (!kernel.ends_document(&fill)).then(|| kernel.position(fill.end));
                let top = if start == Position::Item(0) { top } else { 0.0 };
                let bottom = if end.is_none() { bottom } else { 0.0 };
                let used = f64::from(fill.used) + f64::from(top) + f64::from(bottom);
                (FootnotePart { end, used }, !fill.breaks_a_rule())
            })
            .collect();
        self.note_cuts.insert((note, width, start), cuts.clone());
        cuts
    }

    #[cfg_attr(not(test), allow(dead_code))]
    /// The box of an entity, if it can be asked about as a subtree: a box of the flow.
    pub fn box_of(&self, entity: specs::Entity) -> Option<BoxRef> {
        let found = self
            .tree
            .nodes
            .iter()
            .position(|node| node.entity == entity && node.span.is_some());
        found.map(|index| BoxRef(index as u32))
    }

    /// The number of subtrees that were laid out.
    #[allow(dead_code)]
    pub fn subtrees(&self) -> usize {
        self.subtrees.len()
    }

    /// The number of widths that the document was laid out for.
    pub fn galleys(&self) -> usize {
        self.galleys.len()
    }

    /// The box `root` laid out with its content box `inline` wide.
    fn subtree(&mut self, root: BoxRef, inline: f32) -> Rc<Subtree> {
        let key = (root.0, inline.to_bits());
        if let Some(subtree) = self.subtrees.get(&key) {
            return subtree.clone();
        }
        let root_id = self.tree.nodes.id_for_box(root);
        let inline_contexts =
            self.tree
                .layout_subtree(root_id, inline, self.icb_height, &self.flow.parents);
        let tree = &*self.tree;
        let mut tops = vec![f64::NAN; tree.nodes.len()];
        place(tree, root_id, 0.0, true, &mut tops);
        let content_extent = y(tree, &tops, Anchor::ContentBottom(root_id))
            - y(tree, &tops, Anchor::ContentTop(root_id));
        // the items of the box: its own, or the ones of the content of a container with columns
        let items: &[Item] = match tree
            .node(root_id)
            .columns
            .as_ref()
            .and_then(|columns| columns.inner.as_ref())
        {
            Some(inner) => &inner.items,
            None => {
                let span = tree
                    .node(root_id)
                    .span
                    .as_ref()
                    .expect("the root is part of the flow");
                &self.flow.items[span.start as usize..span.end as usize]
            }
        };
        let mut extents = HashMap::default();
        let mut lines = HashMap::default();
        for item in items {
            match *item {
                Item::Box { node } | Item::Gap { node } => {
                    let (from, to) = self.flow.extents[node.0 as usize];
                    let extent = y(tree, &tops, to) - y(tree, &tops, from);
                    // (a gap at the edge of the box may be made from boxes around it)
                    if extent.is_finite() {
                        extents.insert(node.0, extent);
                    }
                }
                Item::Paragraph { id, .. } => {
                    let node = self.flow.paragraphs[id.0 as usize];
                    if tops[tree.nodes.slot(node)].is_nan() {
                        continue;
                    }
                    lines.insert(node, paragraph_width(tree, node));
                }
                Item::Break { .. } | Item::Container { .. } | Item::Float { .. } => {}
            }
        }
        let subtree = Rc::new(Subtree {
            content_extent,
            extents,
            lines,
            inline_contexts,
        });
        self.subtrees.insert(key, subtree.clone());
        subtree
    }

    /// The lines of a paragraph for a line width and an indent. A paragraph with `inline-block`
    /// boxes may be given the inline context that its boxes were sized for.
    fn paragraph_lines(
        &mut self,
        node: NodeId,
        from: Option<Cut>,
        to: Option<Cut>,
        (line_width, indent): (f32, f32),
        inline_context: Option<InlineView<'_>>,
    ) -> Rc<[ParLine]> {
        let tree = &mut *self.tree;
        let entity = tree.node(node).entity;
        let ifc = inline_context.or_else(|| {
            tree.inline_ctxs
                .get(entity)
                .map(|ifc| ifc.view(tree.break_points))
        });
        let Some(ifc) = ifc else {
            return Rc::from(vec![]);
        };
        // (the cache of the box tree does not know which boxes the context was sized for)
        let mut own_cache = HashMap::default();
        let cache = if inline_context.is_some() {
            &mut own_cache
        } else {
            &mut tree.lines
        };
        let from = from.map(LineCut::of);
        let (line_width, indent) = (PixelLength(line_width), PixelLength(indent));
        let lines = lines_from(
            cache,
            ifc,
            entity.id(),
            from,
            line_width,
            indent,
            tree.text_runs,
            tree.intrinsic_sizes,
            tree.aligns,
        );
        // (the lines of the part of the paragraph that ends at a cut that the paragraph is not
        // broken at are not kept: they are the lines of one page)
        let until;
        let lines: &[_] = match to {
            None => &lines,
            Some(to) => {
                until = lines_until(
                    &lines,
                    ifc,
                    from,
                    LineCut::of(to),
                    line_width,
                    indent,
                    tree.text_runs,
                    tree.intrinsic_sizes,
                    tree.aligns,
                );
                &until
            }
        };
        let limit = tree
            .computed_values
            .get(entity)
            .map_or(umbruch_paginate::HyphenLimit::None, |style| {
                style.text.hyphenate_limit_last.page_end_limit()
            });
        lines
            .iter()
            .map(|line| ParLine {
                hyphen_limit: hyphen_limit_of(ifc, line, limit),
                extent: line.height.to_px_f64(),
                end: LineCut {
                    at: line.to_break,
                    fitness: line.fitness,
                }
                .cut(),
                demerits: line.demerits,
                badness: line.badness,
            })
            .collect()
    }

    /// The ways to break a paragraph for a line width and an indent ([`variants_from`]).
    fn paragraph_variants(
        &mut self,
        node: NodeId,
        from: Option<Cut>,
        (line_width, indent): (f32, f32),
        extra: u32,
        inline_context: Option<InlineView<'_>>,
    ) -> Vec<Rc<[ParLine]>> {
        let tree = &mut *self.tree;
        let entity = tree.node(node).entity;
        // (a paragraph has at most the ways that its `looseness` allows)
        let extra = extra.min(
            tree.computed_values
                .get(entity)
                .map_or(0, |style| style.page.looseness as u32),
        );
        let ifc = inline_context.or_else(|| {
            tree.inline_ctxs
                .get(entity)
                .map(|ifc| ifc.view(tree.break_points))
        });
        let Some(ifc) = ifc else {
            return vec![Rc::from(vec![])];
        };
        let limit = tree
            .computed_values
            .get(entity)
            .map_or(umbruch_paginate::HyphenLimit::None, |style| {
                style.text.hyphenate_limit_last.page_end_limit()
            });
        let mut own_cache = HashMap::default();
        let cache = if inline_context.is_some() {
            &mut own_cache
        } else {
            &mut tree.lines
        };
        variants_from(
            cache,
            ifc,
            entity.id(),
            from.map(LineCut::of),
            PixelLength(line_width),
            PixelLength(indent),
            extra,
            tree.text_runs,
            tree.intrinsic_sizes,
            tree.aligns,
        )
        .iter()
        .map(|lines| {
            lines
                .iter()
                .map(|line| ParLine {
                    hyphen_limit: hyphen_limit_of(ifc, line, limit),
                    extent: line.height.to_px_f64(),
                    end: LineCut {
                        at: line.to_break,
                        fitness: line.fitness,
                    }
                    .cut(),
                    demerits: line.demerits,
                    badness: line.badness,
                })
                .collect()
        })
        .collect()
    }

    fn galley(&mut self, inline: f32) -> Rc<Galley> {
        let key = inline.to_bits();
        if let Some(galley) = self.galleys.get(&key) {
            return galley.clone();
        }
        let icb_height = self.icb_height;
        let tree = &mut *self.tree;
        tree.clear_window();
        tree.set_root_layout_width(inline);
        let root = self.flow.root;
        taffy::compute_root_layout(
            tree,
            root,
            Size {
                width: AvailableSpace::Definite(inline),
                height: AvailableSpace::Definite(self.icb_height),
            },
        );
        let mut tops = vec![0.0f64; tree.nodes.len()];
        place(tree, root, 0.0, true, &mut tops);
        let extents = self
            .flow
            .extents
            .iter()
            .take(self.flow.page_extents)
            .map(|&(from, to)| y(tree, &tops, to) - y(tree, &tops, from))
            .collect();
        let lines = self
            .flow
            .paragraphs
            .iter()
            .filter_map(|&node| Some((node, tree.node(node).measured?)))
            .collect();
        let containers = self
            .flow
            .items
            .iter()
            .filter_map(|item| match *item {
                Item::Container { node, .. } => {
                    let id = tree.nodes.id_for_box(node);
                    let layout = &tree.node(id).layout;
                    let (border, padding) = (layout.border, layout.padding);
                    let edges = ContainerEdges {
                        width: (layout.size.width
                            - border.horizontal_axis_sum()
                            - padding.horizontal_axis_sum())
                        .max(0.0),
                        top: border.top + padding.top,
                        bottom: border.bottom + padding.bottom,
                    };
                    Some((id, edges))
                }
                _ => None,
            })
            .collect();
        // (the layout of the boxes is the one of this width: the next galley replaces it)
        let row_nodes: Vec<NodeId> = self
            .flow
            .items
            .iter()
            .filter_map(|item| match *item {
                Item::Container { node, .. } => Some(tree.nodes.id_for_box(node)),
                _ => None,
            })
            .filter(|&id| tree.node(id).columns.is_none())
            .collect();
        let rows: HashMap<NodeId, Rc<super::rows::RowCuts>> = row_nodes
            .into_iter()
            .map(|id| {
                let cuts = Rc::new(tree.row_cuts(id, (inline, icb_height)));
                // (the page is written with the cuts of the last width that was laid out)
                tree.node_mut(id).row_cuts = Some(cuts.clone());
                (id, cuts)
            })
            .collect();
        let margin = tree.node(root).layout.margin;
        let galley = Rc::new(Galley {
            root_margin: (margin.top, margin.bottom),
            extents,
            lines,
            containers,
            rows,
        });
        self.galleys.insert(key, galley.clone());
        galley
    }
}

/// The width and the indent that the lines of a paragraph were broken for in the layout that the
/// tree has: the ones that the measure function was given, or else the width of its content box.
pub(super) fn paragraph_width(tree: &UmbruchTree, node: NodeId) -> (f32, f32) {
    tree.node(node).measured.unwrap_or_else(|| {
        let layout = &tree.node(node).layout;
        let edges = layout.border.horizontal_axis_sum() + layout.padding.horizontal_axis_sum();
        ((layout.size.width - edges).max(0.0), 0.0)
    })
}

/// The top of every box of the flow in the document, as the galley is laid out.
fn place(tree: &UmbruchTree, id: NodeId, parent: f64, is_root: bool, tops: &mut Vec<f64>) {
    let node = tree.node(id);
    // (the root is where the content area of the page starts)
    let top = if is_root {
        0.0
    } else {
        parent + f64::from(node.layout.location.y)
    };
    tops[tree.nodes.slot(id)] = top;
    // the boxes in a container with columns are in its own flow, if it is the root
    let inner = node
        .columns
        .as_ref()
        .filter(|_| is_root)
        .and_then(|columns| columns.inner.as_ref());
    if let Some(span) = inner.map(|inner| &inner.span).or(node.span.as_ref()) {
        for &kid in &span.kids {
            place(tree, kid, top, false, tops);
        }
    }
}

fn y(tree: &UmbruchTree, tops: &[f64], anchor: Anchor) -> f64 {
    let top = |id: NodeId| tops[tree.nodes.slot(id)];
    let height = |id: NodeId| f64::from(tree.node(id).layout.size.height);
    let is_table = |id: NodeId| tree.node(id).content == super::tree::Content::Table;
    match anchor {
        Anchor::Top(id) => top(id),
        Anchor::Bottom(id) => top(id) + height(id),
        Anchor::MarginTop(id) => top(id) - f64::from(tree.node(id).layout.margin.top),
        Anchor::ContentTop(id) if is_table(id) => {
            let first = tree
                .node(id)
                .span
                .as_ref()
                .and_then(|span| span.kids.first())
                .copied();
            first.map_or(top(id), top)
        }
        Anchor::ContentBottom(id) if is_table(id) => {
            let last = tree
                .node(id)
                .span
                .as_ref()
                .and_then(|span| span.kids.last())
                .copied();
            last.map_or(top(id) + height(id), |last| top(last) + height(last))
        }
        Anchor::ContentTop(id) => {
            let layout = &tree.node(id).layout;
            top(id) + f64::from(layout.border.top + layout.padding.top)
        }
        Anchor::ContentBottom(id) => {
            let layout = &tree.node(id).layout;
            top(id) + height(id) - f64::from(layout.border.bottom + layout.padding.bottom)
        }
    }
}

thread_local! {
    /// The storage of the pagination kernels of the thread: a kernel borrows one while it works
    /// and gives it back, so that the next one does not allocate its own. (A kernel for columns
    /// works while the one for pages does, so there can be more than one.)
    static WORKSPACES: std::cell::RefCell<Vec<umbruch_paginate::Workspace>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn take_workspace() -> umbruch_paginate::Workspace {
    WORKSPACES.with_borrow_mut(Vec::pop).unwrap_or_default()
}

pub(super) fn return_workspace(workspace: umbruch_paginate::Workspace) {
    WORKSPACES.with_borrow_mut(|workspaces| workspaces.push(workspace));
}

impl LayoutService for TreeService<'_, '_, '_> {
    fn take_workspace(&mut self) -> umbruch_paginate::Workspace {
        take_workspace()
    }

    fn return_workspace(&mut self, workspace: umbruch_paginate::Workspace) {
        return_workspace(workspace);
    }

    fn extent(&mut self, node: NodeRef, page_inline: f32) -> f64 {
        self.galley(page_inline).extents[node.0 as usize]
    }

    fn lines(&mut self, par: ParId, from: Option<Cut>, page_inline: f32) -> Rc<[ParLine]> {
        let key = (par.0, from.map(|cut| cut.0), page_inline.to_bits());
        if let Some(lines) = self.lines.get(&key) {
            return lines.clone();
        }
        let galley = self.galley(page_inline);
        let node = self.flow.paragraphs[par.0 as usize];
        let width = galley
            .lines
            .get(&node)
            .copied()
            .unwrap_or_else(|| paragraph_width(self.tree, node));
        let lines = self.paragraph_lines(node, from, None, width, None);
        self.lines.insert(key, lines.clone());
        lines
    }

    fn variants(
        &mut self,
        par: ParId,
        from: Option<Cut>,
        page_inline: f32,
        extra: u32,
    ) -> Vec<Rc<[ParLine]>> {
        let key = (par.0, from.map(|cut| cut.0), page_inline.to_bits(), extra);
        if let Some(variants) = self.variants.get(&key) {
            return variants.clone();
        }
        let galley = self.galley(page_inline);
        let node = self.flow.paragraphs[par.0 as usize];
        let width = galley
            .lines
            .get(&node)
            .copied()
            .unwrap_or_else(|| paragraph_width(self.tree, node));
        let variants = self.paragraph_variants(node, from, width, extra, None);
        self.variants.insert(key, variants.clone());
        variants
    }

    fn variants_in(
        &mut self,
        root: BoxRef,
        par: ParId,
        from: Option<Cut>,
        inline: f32,
        extra: u32,
    ) -> Vec<Rc<[ParLine]>> {
        let key = (
            root.0,
            par.0,
            from.map(|cut| cut.0),
            inline.to_bits(),
            extra,
        );
        if let Some(variants) = self.subtree_variants.get(&key) {
            return variants.clone();
        }
        let subtree = self.subtree(root, inline);
        let node = self.flow.paragraphs[par.0 as usize];
        let width = *subtree
            .lines
            .get(&node)
            .expect("the paragraph is inside the subtree");
        let variants = self.paragraph_variants(
            node,
            from,
            width,
            extra,
            subtree
                .inline_contexts
                .get(&node)
                .map(crate::layout::inline::ParagraphCopy::view),
        );
        self.subtree_variants.insert(key, variants.clone());
        variants
    }

    fn lines_to(
        &mut self,
        par: ParId,
        from: Option<Cut>,
        to: Cut,
        page_inline: f32,
    ) -> Rc<[ParLine]> {
        let galley = self.galley(page_inline);
        let node = self.flow.paragraphs[par.0 as usize];
        let width = galley
            .lines
            .get(&node)
            .copied()
            .unwrap_or_else(|| paragraph_width(self.tree, node));
        self.paragraph_lines(node, from, Some(to), width, None)
    }

    fn lines_to_in(
        &mut self,
        root: BoxRef,
        par: ParId,
        from: Option<Cut>,
        to: Cut,
        inline: f32,
    ) -> Rc<[ParLine]> {
        let subtree = self.subtree(root, inline);
        let node = self.flow.paragraphs[par.0 as usize];
        let width = *subtree
            .lines
            .get(&node)
            .expect("the paragraph is inside the subtree");
        self.paragraph_lines(
            node,
            from,
            Some(to),
            width,
            subtree
                .inline_contexts
                .get(&node)
                .map(crate::layout::inline::ParagraphCopy::view),
        )
    }

    fn fragment(
        &mut self,
        container: BoxRef,
        from: Option<ContainerCut>,
        page_inline: f32,
        available: f64,
    ) -> Rc<[Fragment]> {
        let key = (
            container.0,
            from,
            page_inline.to_bits(),
            available.to_bits(),
        );
        if let Some(fragments) = self.fragments.get(&key) {
            return fragments.clone();
        }
        let id = self.tree.nodes.id_for_box(container);
        // a table row that is split over pages
        let row = self.galley(page_inline).rows.get(&id).cloned();
        if let Some(cuts) = row {
            let fragments: Rc<[Fragment]> = Rc::from(super::rows::row_fragments(
                &cuts,
                from,
                available,
                (page_inline, self.icb_height),
            ));
            self.fragments.insert(key, fragments.clone());
            return fragments;
        }
        let edges = *self
            .galley(page_inline)
            .containers
            .get(&id)
            .expect("the container is in the flow");
        // (the padding and the border at the top are the first fragment's)
        let top = if from.is_none() { edges.top } else { 0.0 };
        // The fragment that fills the page, and fragments that end earlier, which the page can
        // take instead of it: a fragment that has an orphan or a widow, or a break that should be
        // avoided, is not the only one that the container can have.
        let earlier = self.tree.earlier_fragments;
        let step = self.line_step(id, edges.width);
        let mut found: Vec<Fragment> = vec![];
        for earlier in 0..=earlier {
            let planned = available - f64::from(earlier) * step;
            if earlier > 0 && planned - f64::from(top) <= step {
                break;
            }
            let (_, plan) = super::columns::fragment_plan(
                self,
                id,
                edges.width,
                from,
                page_inline,
                available,
                top,
                edges.bottom,
                planned,
            );
            if found.iter().any(|fragment| fragment.end == plan.end) {
                continue;
            }
            let bottom = if plan.end.is_none() {
                edges.bottom
            } else {
                0.0
            };
            found.push(Fragment {
                end: plan.end,
                used: f64::from(plan.height + top + bottom),
                end_kind: plan.end_kind,
                orphan_violation: plan.orphan_violation,
                widow_violation: plan.widow_violation,
                avoid_violation: plan.avoid_violation,
            });
        }
        // (in the order of growing content)
        found.sort_by(|left, right| left.used.total_cmp(&right.used));
        let fragments: Rc<[Fragment]> = Rc::from(found);
        self.fragments.insert(key, fragments.clone());
        fragments
    }

    fn footnote_calls(&self, par: ParId, from: Option<Cut>, to: Option<Cut>) -> Vec<FootnoteCall> {
        let Some(calls) = self.footnotes.get(&par) else {
            return vec![];
        };
        let from = from.map_or(0, |cut| LineCut::of(cut).at);
        let to = to.map_or(usize::MAX, |cut| LineCut::of(cut).at);
        let first = calls.partition_point(|&(after_call, _)| after_call <= from);
        calls[first..]
            .iter()
            .take_while(|&&(after_call, _)| after_call <= to)
            .map(|&(_, body)| body)
            .collect()
    }

    fn box_footnote_calls(&self, item: usize) -> Vec<FootnoteCall> {
        self.calls_of_leaf(self.flow.leaves.get(item).copied().flatten())
    }

    fn container_footnote_calls(
        &mut self,
        container: BoxRef,
        from: Option<umbruch_paginate::ContainerCut>,
        to: Option<umbruch_paginate::ContainerCut>,
        page_inline: f32,
    ) -> Vec<FootnoteCall> {
        if self.node_calls.is_empty() {
            return vec![];
        }
        let id = self.tree.nodes.id_for_box(container);
        let Some(inner) = self
            .tree
            .node(id)
            .columns
            .as_ref()
            .and_then(|columns| columns.inner.clone())
        else {
            return self.row_footnote_calls(id, from, to, page_inline);
        };
        let mut found = vec![];
        for (index, item) in inner.items.iter().enumerate() {
            let index = index as u32;
            // (a call is on the fragment that has the line that it is on: as in a paragraph,
            // the lines after the cut `from` up to the cut `to`)
            let after_start = |after_call: Option<usize>| match from {
                None => true,
                Some(cut) if index != cut.item as u32 => index > cut.item as u32,
                Some(umbruch_paginate::ContainerCut { cut: None, .. }) => true,
                Some(umbruch_paginate::ContainerCut { cut: Some(cut), .. }) => {
                    after_call.is_some_and(|at| at > LineCut::of(cut).at)
                }
            };
            let before_end = |after_call: Option<usize>| match to {
                None => true,
                Some(cut) if index != cut.item as u32 => index < cut.item as u32,
                Some(umbruch_paginate::ContainerCut { cut: None, .. }) => false,
                Some(umbruch_paginate::ContainerCut { cut: Some(cut), .. }) => {
                    after_call.is_some_and(|at| at <= LineCut::of(cut).at)
                }
            };
            match *item {
                Item::Paragraph { id: par, .. } => {
                    let Some(calls) = self.footnotes.get(&par) else {
                        continue;
                    };
                    for &(after_call, call) in calls {
                        if after_start(Some(after_call)) && before_end(Some(after_call)) {
                            found.push(call);
                        }
                    }
                }
                // (a box that is one piece, such as a table: its calls are with it)
                Item::Box { .. } if after_start(None) && before_end(None) => {
                    self.subtree_calls_of(
                        inner.leaves.get(index as usize).copied().flatten(),
                        &mut found,
                    );
                }
                _ => {}
            }
        }
        found
    }

    fn footnote_part(
        &mut self,
        note: BoxRef,
        start: Position,
        inline: f32,
        available: f64,
        force: bool,
    ) -> Option<FootnotePart> {
        let cuts = self.note_cuts(note, start, inline);
        cuts.iter()
            .rev()
            .find(|(part, legal)| *legal && part.used <= available + 0.001)
            .or_else(|| {
                force
                    .then(|| {
                        cuts.iter()
                            .rev()
                            .find(|(part, _)| part.used <= available + 0.001)
                            .or_else(|| cuts.first())
                    })
                    .flatten()
            })
            .map(|(part, _)| *part)
    }

    fn container_floats(&mut self, container: BoxRef) -> Rc<[umbruch_paginate::ContainerFloat]> {
        let id = self.tree.nodes.id_for_box(container);
        let inner = self
            .tree
            .node(id)
            .columns
            .as_ref()
            .and_then(|columns| columns.inner.clone());
        inner
            .map(|inner| {
                inner
                    .hoisted
                    .iter()
                    .map(|&(node, side, anchor)| umbruch_paginate::ContainerFloat {
                        node: self.tree.nodes.box_ref(node),
                        side,
                        anchor,
                    })
                    .collect()
            })
            .unwrap_or_else(|| Rc::from(vec![]))
    }

    fn float_extent(&mut self, float: BoxRef, page_inline: f32) -> f64 {
        let key = (float.0, page_inline.to_bits());
        if let Some(&extent) = self.floats.get(&key) {
            return extent;
        }
        let id = self.tree.nodes.id_for_box(float);
        let extent = f64::from(
            self.tree
                .layout_float(id, page_inline, self.icb_height)
                .outer_height(),
        );
        self.floats.insert(key, extent);
        extent
    }

    fn content_extent(&mut self, root: BoxRef, inline: f32) -> f64 {
        self.subtree(root, inline).content_extent
    }

    fn extent_in(&mut self, root: BoxRef, node: NodeRef, inline: f32) -> f64 {
        let subtree = self.subtree(root, inline);
        *subtree
            .extents
            .get(&node.0)
            .expect("the box or the gap is inside the subtree")
    }

    fn lines_in(
        &mut self,
        root: BoxRef,
        par: ParId,
        from: Option<Cut>,
        inline: f32,
    ) -> Rc<[ParLine]> {
        let key = (root.0, par.0, from.map(|cut| cut.0), inline.to_bits());
        if let Some(lines) = self.subtree_lines.get(&key) {
            return lines.clone();
        }
        let subtree = self.subtree(root, inline);
        let node = self.flow.paragraphs[par.0 as usize];
        let width = *subtree
            .lines
            .get(&node)
            .expect("the paragraph is inside the subtree");
        let lines = self.paragraph_lines(
            node,
            from,
            None,
            width,
            subtree
                .inline_contexts
                .get(&node)
                .map(crate::layout::inline::ParagraphCopy::view),
        );
        self.subtree_lines.insert(key, lines.clone());
        lines
    }
}

/// Where the line should not be the last of a page or a column: `limit` (what
/// `hyphenate-limit-last` of the paragraph says) if the line ends in a hyphen.
fn hyphen_limit_of(
    ifc: InlineView<'_>,
    line: &crate::layout::inline::MeasuredLine,
    limit: umbruch_paginate::HyphenLimit,
) -> umbruch_paginate::HyphenLimit {
    if limit != umbruch_paginate::HyphenLimit::None && ifc.break_points[line.to_break].hyphen() {
        limit
    } else {
        umbruch_paginate::HyphenLimit::None
    }
}
