//! Ordered layout occurrences for the paint compiler. ECS entities continue to own paint data.

use std::ops::Range;

use rustc_hash::FxHashMap;
use specs::{Entity, Join, World, WorldExt};

use super::components::{
    ContainingBlock, Decoration, Fragmented, ImageBox, PaintGraphics, PaintMarginBoxes,
    PaintParagraphs, Paragraph, Position, TextOperator, VectorGraphics,
};
use super::normal_formatting::Pages;
use super::paint_events::PaintKind;

pub type FragmentId = usize;

#[derive(Clone, Copy, Debug)]
pub(super) enum FragmentKind {
    Box { continuation: bool, repeated: bool },
    Line,
    Column(usize),
    ColumnRule,
    FootnoteArea,
    Paragraph,
    InlineBox,
    InlineGraphics,
    MarginBox,
    Embedded,
}

/// One placed occurrence. The placement parent describes the layout traversal, which can place an
/// out-of-flow box under its containing block. The source box parent is recorded separately.
#[derive(Debug)]
pub(super) struct Fragment {
    pub kind: FragmentKind,
    pub source: Option<Entity>,
    pub box_parent: Option<Entity>,
    pub box_order: Option<usize>,
    pub parent: Option<FragmentId>,
    pub containing_block: Option<FragmentId>,
    pub page: usize,
    pub position: Option<Position>,
    pub backing: Option<Entity>,
    pub decoration: Option<Entity>,
    pub children: Range<usize>,
}

impl Fragment {
    pub fn new(
        kind: FragmentKind,
        source: Option<Entity>,
        parent: Option<FragmentId>,
        page: usize,
    ) -> Self {
        Self {
            kind,
            source,
            parent,
            page,
            box_parent: None,
            box_order: None,
            containing_block: None,
            position: None,
            backing: None,
            decoration: None,
            children: 0..0,
        }
    }

    pub fn with_entity(mut self, entity: Entity, position: Position) -> Self {
        self.backing = Some(entity);
        self.position = Some(position);
        self
    }
}

#[derive(Debug, Default)]
pub(crate) struct FragmentTree {
    fragments: Vec<Fragment>,
    children: Vec<FragmentId>,
    page_roots: Vec<Range<usize>>,
    roots: Vec<FragmentId>,
    paint: FxHashMap<(usize, PaintKind, Entity), usize>,
}

/// Inline boxes are placed after pagination and may move to another page with their line.
#[derive(Default)]
pub struct InlinePlacements(pub Vec<(Entity, Entity)>);

impl FragmentTree {
    pub(super) fn push(&mut self, fragment: Fragment) -> FragmentId {
        let id = self.fragments.len();
        self.fragments.push(fragment);
        id
    }

    /// Moves the fragments of the entities of `moved` to their new positions.
    pub(super) fn reposition(&mut self, moved: &std::collections::HashMap<Entity, Position>) {
        for fragment in &mut self.fragments {
            if let Some(position) = fragment.backing.and_then(|entity| moved.get(&entity)) {
                fragment.position = Some(*position);
            }
        }
    }

    pub(super) fn get_mut(&mut self, id: FragmentId) -> &mut Fragment {
        &mut self.fragments[id]
    }

    pub(super) fn all(&self) -> &[Fragment] {
        &self.fragments
    }

    pub(super) fn fragment(&self, id: FragmentId) -> &Fragment {
        &self.fragments[id]
    }

    pub(super) fn roots(&self) -> impl ExactSizeIterator<Item = &[FragmentId]> {
        self.page_roots
            .iter()
            .map(|range| &self.roots[range.clone()])
    }

    pub(super) fn children(&self, id: FragmentId) -> &[FragmentId] {
        &self.children[self.fragment(id).children.clone()]
    }

    pub(crate) fn claims(&self, page: usize, kind: PaintKind, entity: Entity) -> usize {
        self.paint.get(&(page, kind, entity)).copied().unwrap_or(0)
    }

    fn pack(&mut self, page_count: usize) {
        let mut counts = vec![0; self.fragments.len()];
        let mut root_counts = vec![0; page_count];
        for fragment in &self.fragments {
            if let Some(parent) = fragment.parent {
                counts[parent] += 1;
            } else {
                root_counts[fragment.page] += 1;
            }
        }

        fn ranges(counts: Vec<usize>) -> (Vec<Range<usize>>, usize) {
            let mut end = 0;
            let ranges = counts
                .into_iter()
                .map(|count| {
                    let start = end;
                    end += count;
                    start..end
                })
                .collect();
            (ranges, end)
        }

        let (children, child_count) = ranges(counts);
        for (fragment, range) in self.fragments.iter_mut().zip(children) {
            fragment.children = range;
        }
        let (roots, root_count) = ranges(root_counts);
        self.page_roots = roots;
        self.children.resize(child_count, 0);
        self.roots.resize(root_count, 0);
        let mut child_next: Vec<_> = self.fragments.iter().map(|f| f.children.start).collect();
        let mut root_next: Vec<_> = self.page_roots.iter().map(|r| r.start).collect();
        for (id, fragment) in self.fragments.iter().enumerate() {
            let (next, buffer) = match fragment.parent {
                Some(parent) => (&mut child_next[parent], &mut self.children),
                None => (&mut root_next[fragment.page], &mut self.roots),
            };
            buffer[*next] = id;
            *next += 1;
        }
    }

    pub(super) fn dump(&self) -> serde_json::Value {
        use serde_json::json;
        let fragments: Vec<_> = self.fragments.iter().enumerate().map(|(id, f)| {
            let (kind, continuation, repeated, column) = match f.kind {
                FragmentKind::Box { continuation, repeated } => ("box", continuation, repeated, None),
                FragmentKind::Line => ("line", false, false, None),
                FragmentKind::Column(index) => ("column", false, false, Some(index)),
                FragmentKind::ColumnRule => ("column_rule", false, false, None),
                FragmentKind::FootnoteArea => ("footnote_area", false, false, None),
                FragmentKind::Paragraph => ("paragraph", false, false, None),
                FragmentKind::InlineBox => ("inline_box", false, false, None),
                FragmentKind::InlineGraphics => ("inline_graphics", false, false, None),
                FragmentKind::MarginBox => ("margin_box", false, false, None),
                FragmentKind::Embedded => ("embedded", false, false, None),
            };
            json!({
                "id": id, "kind": kind, "source": f.source.map(Entity::id),
                "box_parent": f.box_parent.map(Entity::id), "box_order": f.box_order, "parent": f.parent,
                "containing_block": f.containing_block, "page": f.page,
                "rect": f.position.map(|p| [p.x.to_px(), p.y.to_px(), p.width.to_px(), p.height.to_px()]),
                "backing": f.backing.map(Entity::id), "decoration": f.decoration.map(Entity::id),
                "children": &self.children[f.children.clone()],
                "continuation": continuation, "repeated": repeated, "column": column,
            })
        }).collect();
        let pages: Vec<_> = self.page_roots.iter().map(|roots| {
            json!({"backgrounds": ["page", "canvas"], "roots": &self.roots[roots.clone()]})
        }).collect();
        json!({"pages": pages, "fragments": fragments})
    }
}

/// Resolve positions after placement and attach generated paintables to their existing anchors.
pub(super) fn finalize(world: &World) {
    let mut tree = world.write_resource::<FragmentTree>();
    let positions = world.read_storage::<Position>();
    let decorations = world.read_storage::<Decoration>();
    let fragmented = world.read_storage::<Fragmented>();
    let paragraphs = world.read_storage::<Paragraph>();
    let containing_blocks = world.read_storage::<ContainingBlock>();
    let entities = world.entities();
    let mut anchors = FxHashMap::default();

    for (id, fragment) in tree.fragments.iter_mut().enumerate() {
        if let Some(decoration) = fragment.decoration.and_then(|entity| positions.get(entity)) {
            fragment.position = Some(*decoration);
            fragment.page = decoration.page;
        } else if let Some(position) = fragment.backing.and_then(|entity| positions.get(entity)) {
            fragment.position = Some(*position);
            fragment.page = position.page;
        }
        if let Some(entity) = fragment.backing {
            anchors.insert(entity, id);
            if fragment.decoration.is_none()
                && decorations.get(entity).is_some()
                && fragmented.get(entity).is_none()
            {
                fragment.decoration = Some(entity);
            }
        }
    }

    let attach = |tree: &mut FragmentTree,
                  anchors: &mut FxHashMap<Entity, FragmentId>,
                  entity,
                  owner,
                  anchor: Option<Entity>,
                  kind| {
        if anchors.contains_key(&entity) {
            return;
        }
        let Some(&position) = positions.get(entity) else {
            return;
        };
        let parent = anchor.and_then(|entity| anchors.get(&entity).copied());
        let mut fragment =
            Fragment::new(kind, Some(owner), parent, position.page).with_entity(entity, position);
        if decorations.get(entity).is_some() && fragmented.get(entity).is_none() {
            fragment.decoration = Some(entity);
        }
        anchors.insert(entity, tree.push(fragment));
    };
    if let Some(placements) = world.try_fetch::<InlinePlacements>() {
        for &(entity, line) in &placements.0 {
            if let Some(&id) = anchors.get(&entity) {
                if let Some(&parent) = anchors.get(&line) {
                    tree.fragments[id].parent = Some(parent);
                }
            } else {
                attach(
                    &mut tree,
                    &mut anchors,
                    entity,
                    entity,
                    Some(line),
                    FragmentKind::InlineBox,
                );
            }
        }
    }
    if let Some(records) = world.try_fetch::<PaintParagraphs>() {
        for record in &records.0 {
            attach(
                &mut tree,
                &mut anchors,
                record.paragraph,
                record.owner,
                Some(record.first_line),
                FragmentKind::Paragraph,
            );
        }
    }
    if let Some(records) = world.try_fetch::<PaintGraphics>() {
        for record in &records.0 {
            attach(
                &mut tree,
                &mut anchors,
                record.entity,
                record.owner,
                Some(record.line),
                FragmentKind::InlineGraphics,
            );
        }
    }
    if let Some(records) = world.try_fetch::<PaintMarginBoxes>() {
        for record in &records.0 {
            for entity in [record.decoration, record.paragraph, record.text_decoration]
                .into_iter()
                .flatten()
            {
                attach(
                    &mut tree,
                    &mut anchors,
                    entity,
                    entity,
                    None,
                    FragmentKind::MarginBox,
                );
            }
        }
    }
    for (owner, paragraph) in (&entities, &paragraphs).join() {
        for op in paragraph.ops.iter() {
            if let TextOperator::Embed { entity, .. } = *op {
                attach(
                    &mut tree,
                    &mut anchors,
                    entity,
                    entity,
                    Some(owner),
                    FragmentKind::Embedded,
                );
            }
        }
    }
    for (entity, block) in (&entities, &containing_blocks).join() {
        attach(
            &mut tree,
            &mut anchors,
            entity,
            entity,
            Some(block.entity),
            FragmentKind::Embedded,
        );
    }

    // A group placed on a later page can have a parent from its initial layout location.
    // Keep its source relationship but detach the cross-page placement edge in the packed tree.
    for id in 0..tree.fragments.len() {
        if let Some(parent) = tree.fragments[id].parent {
            if tree.fragments[parent].page != tree.fragments[id].page {
                tree.fragments[id].parent = None;
            }
        }
    }

    if log::log_enabled!(target: "umbruch::paint_coverage", log::Level::Debug) {
        let graphics = world.read_storage::<VectorGraphics>();
        let images = world.read_storage::<ImageBox>();
        let mut paint = FxHashMap::default();
        for fragment in &tree.fragments {
            let mut record =
                |kind, entity| *paint.entry((fragment.page, kind, entity)).or_default() += 1;
            if let Some(entity) = fragment.decoration {
                record(PaintKind::Decoration, entity);
            }
            if let Some(entity) = fragment.backing {
                if images.get(entity).is_some() {
                    record(PaintKind::Image, entity);
                }
                if paragraphs.get(entity).is_some() {
                    record(PaintKind::Paragraph, entity);
                }
                if graphics.get(entity).is_some() {
                    record(PaintKind::VectorGraphics, entity);
                }
            }
        }
        tree.paint = paint;
    }
    let pages = world.read_resource::<Option<Pages>>();
    tree.pack(pages.as_ref().map_or(0, Pages::num_pages));
}
