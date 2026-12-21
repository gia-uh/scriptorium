//! Compile the fragments of a page in CSS painting order (CSS 2 Appendix E).
//!
//! Every box is painted in the layer that CSS gives it, whatever it is: a block, a float, an
//! inline-level box, a flex or grid item, a table and the parts of a table, a box in a column.
//! Contexts participate as units in their parent's ordering. A *real* context (the root, a box
//! with a stack level or with a transform, an opacity and the like) takes its positioned
//! descendants and the contexts of its descendants with it. A *pseudo* context paints as a unit
//! and has the layers inside, but the positioned descendants and the contexts in it belong to the
//! real context around it: that is a positioned box with an automatic stack level (painted with
//! the positioned boxes, step 8), a float (step 5), and the boxes that paint as if they were
//! `inline-block`s (step 7): the inline-level boxes that are atomic, and the flex and grid items.
//! The collapsed borders of a table are painted in the layer of the backgrounds, after all that
//! the table has in it that is painted there.

use rustc_hash::FxHashMap;
use specs::{Entity, ReadStorage, World, WorldExt};

use super::components::{
    Decoration, ImageBox, Paragraph, Position, RootNode, TransformScopes, VectorGraphics,
};
use super::fragments::{FragmentId, FragmentKind, FragmentTree};
use super::paint_events::{PagePlan, PaintEntry};
use crate::style::properties::computed::ComputedValues;
use crate::style::properties::specified::{Display, Float, PositionSpec, StackLevel};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    ContextBackground,
    Negative,
    BlockBackground,
    Float,
    Inline,
    Zero,
    Positive,
    Margin,
}

enum Item {
    Paint(PaintEntry),
    Context(usize),
}

struct Entry {
    parent: usize,
    phase: Phase,
    level: i32,
    item: Item,
}

#[derive(Default)]
struct Compiler {
    entries: Vec<Entry>,
    effects: Vec<Option<Entity>>,
    /// The parts with collapsed borders of the tables that are being visited, innermost last.
    tables: Vec<Vec<Entity>>,
    /// The text of the boxes that are being visited, innermost last, and the context that it is
    /// painted in. The text of a paragraph is one entry, which is painted after what is in its
    /// lines (the backgrounds and borders of the inline boxes, the atomic inline-level boxes, the
    /// images), as the text of a line is in CSS (Appendix E, step 7).
    text: Vec<(usize, Vec<PaintEntry>)>,
}

impl Compiler {
    fn push(&mut self, parent: usize, phase: Phase, entry: PaintEntry) {
        self.entries.push(Entry {
            parent,
            phase,
            level: 0,
            item: Item::Paint(entry),
        });
    }

    /// The context of the box whose scope `owner` is (the root context for none).
    fn context_of(&self, owner: Option<Entity>) -> usize {
        owner.map_or(0, |owner| {
            self.effects
                .iter()
                .rposition(|effect| *effect == Some(owner))
                .unwrap_or(0)
        })
    }

    fn context(&mut self, parent: usize, level: i32, effect: Option<Entity>) -> usize {
        let phase = match level.cmp(&0) {
            std::cmp::Ordering::Less => Phase::Negative,
            std::cmp::Ordering::Equal => Phase::Zero,
            std::cmp::Ordering::Greater => Phase::Positive,
        };
        self.context_at(parent, phase, level, effect)
    }

    /// A pseudo context: painted as a unit in the layer `phase` of `parent`.
    fn pseudo(&mut self, parent: usize, phase: Phase) -> usize {
        self.context_at(parent, phase, 0, None)
    }

    fn context_at(
        &mut self,
        parent: usize,
        phase: Phase,
        level: i32,
        effect: Option<Entity>,
    ) -> usize {
        let id = self.effects.len();
        self.effects.push(effect);
        self.entries.push(Entry {
            parent,
            phase,
            level,
            item: Item::Context(id),
        });
        id
    }

    fn finish(mut self) -> PagePlan {
        // Tie order is the source traversal order. Pack entries into ranges for replay.
        self.entries
            .sort_by_key(|entry| (entry.parent, entry.phase, entry.level));
        let mut ranges = vec![0..0; self.effects.len()];
        for (index, entry) in self.entries.iter().enumerate() {
            let range = &mut ranges[entry.parent];
            if range.start == range.end {
                range.start = index;
            }
            range.end = index + 1;
        }
        let mut entries = vec![PaintEntry::PageBackground, PaintEntry::CanvasBackground];
        self.flatten(0, &ranges, &mut entries);
        PagePlan { entries }
    }

    fn flatten(
        &self,
        context: usize,
        ranges: &[std::ops::Range<usize>],
        entries: &mut Vec<PaintEntry>,
    ) {
        if let Some(owner) = self.effects[context] {
            entries.push(PaintEntry::BeginScope(owner));
        }
        for entry in &self.entries[ranges[context].clone()] {
            match entry.item {
                Item::Context(id) => self.flatten(id, ranges, entries),
                Item::Paint(item) => entries.push(item),
            }
        }
        if let Some(owner) = self.effects[context] {
            entries.push(PaintEntry::EndScope(owner));
        }
    }
}

struct Inputs<'a, 'w> {
    tree: &'a FragmentTree,
    styles: ReadStorage<'w, ComputedValues>,
    decorations: ReadStorage<'w, Decoration>,
    positions: ReadStorage<'w, Position>,
    images: ReadStorage<'w, ImageBox>,
    paragraphs: ReadStorage<'w, Paragraph>,
    graphics: ReadStorage<'w, VectorGraphics>,
    effects: &'a TransformScopes,
    root: Option<Entity>,
}

impl Inputs<'_, '_> {
    fn compile_page(&self, page: usize, roots: &[FragmentId]) -> PagePlan {
        // the fragments of a box on this page (a box that is cut by a column or a repeated
        // header has more than one)
        let mut by_source: FxHashMap<Entity, Vec<FragmentId>> = FxHashMap::default();
        let mut ids = roots.to_vec();
        let mut cursor = 0;
        while let Some(&id) = ids.get(cursor) {
            let fragment = self.tree.fragment(id);
            ids.extend_from_slice(self.tree.children(id));
            cursor += 1;
            if matches!(fragment.kind, FragmentKind::Box { .. }) {
                if let Some(source) = fragment.source {
                    by_source.entry(source).or_default().push(id);
                }
            }
        }

        // Restore the source parent of a hoisted box. The containing block located its
        // geometry, but a different ancestor can own its stack level and effects. Where that
        // ancestor has no fragment on this page, the box stays with its containing block.
        let mut children = Vec::with_capacity(ids.len());
        for id in ids {
            let fragment = self.tree.fragment(id);
            let source_parent = fragment
                .containing_block
                .and(fragment.box_parent)
                .and_then(|parent| by_source.get(&parent))
                .map(|candidates| self.fragment_around(candidates, fragment.position.as_ref()));
            children.push((
                source_parent.or(fragment.parent),
                fragment.box_order.unwrap_or(usize::MAX),
                id,
            ));
        }
        children.sort_unstable();
        let mut compiler = Compiler::default();
        compiler.effects.push(None);
        self.visit_children(page, None, 0, 0, &children, &mut compiler);
        compiler.finish()
    }

    /// Which of the fragments of a box a box that is placed in it belongs to: the one that holds
    /// its top left corner, else the first.
    fn fragment_around(
        &self,
        candidates: &[FragmentId],
        position: Option<&Position>,
    ) -> FragmentId {
        let holds = |id: &&FragmentId| {
            let (Some(inner), Some(outer)) = (position, self.tree.fragment(**id).position) else {
                return false;
            };
            inner.x >= outer.x
                && inner.x <= outer.x + outer.width
                && inner.y >= outer.y
                && inner.y <= outer.y + outer.height
        };
        candidates
            .iter()
            .find(holds)
            .copied()
            .unwrap_or(candidates[0])
    }

    fn visit_children(
        &self,
        page: usize,
        parent: Option<FragmentId>,
        stacking_context: usize,
        local: usize,
        children: &[(Option<FragmentId>, usize, FragmentId)],
        compiler: &mut Compiler,
    ) {
        let start = children.partition_point(|(owner, _, _)| *owner < parent);
        for &(_, _, id) in children[start..]
            .iter()
            .take_while(|(owner, _, _)| *owner == parent)
        {
            let fragment = self.tree.fragment(id);
            let mut stacking_context = stacking_context;
            let mut local = local;
            let mut background = Phase::BlockBackground;
            let mut table = false;
            // an absolutely positioned box that the `overflow` of its parent does not cut off is
            // not in the scope of the parent
            if let Some(source) = fragment
                .source
                .filter(|source| self.effects.escaped.contains(source))
            {
                let scope = compiler.context_of(self.effects.scope.get(&source).copied());
                stacking_context = scope;
                local = scope;
            }
            if matches!(fragment.kind, FragmentKind::Box { .. }) {
                let source = fragment.source;
                let style = source.and_then(|entity| self.styles.get(entity));
                let display = style.map(|style| style.box_.display);
                let positioned =
                    style.is_some_and(|style| style.box_.position != PositionSpec::Static);
                // (the items of a flex or grid container are painted like `inline-block`s, and
                // the `z-index` of an item that is not positioned counts)
                let item = !positioned
                    && fragment
                        .box_parent
                        .and_then(|parent| self.styles.get(parent))
                        .is_some_and(|parent| parent.box_.display.is_flex_or_grid());
                let level = match style.map(|style| style.box_.z_index) {
                    Some(StackLevel::Integer(level)) if positioned || item => Some(level),
                    _ => None,
                };
                // (the scope of a box is the one of its first part: a part that is on another page
                // has none)
                let effect = source.filter(|entity| {
                    self.effects.boxes.contains_key(entity)
                        && self
                            .positions
                            .get(*entity)
                            .is_some_and(|position| position.page == page)
                });
                table = display.is_some_and(Display::is_table);
                if source == self.root {
                    background = Phase::ContextBackground;
                    if effect.is_some() {
                        // The root is stacked as a unit, with its own background underneath its children.
                        local = compiler.context(stacking_context, 0, effect);
                        stacking_context = local;
                    }
                } else if effect.is_some() || level.is_some() {
                    local = compiler.context(stacking_context, level.unwrap_or(0), effect);
                    stacking_context = local;
                    background = Phase::ContextBackground;
                } else if positioned {
                    local = compiler.context(stacking_context, 0, None);
                    background = Phase::ContextBackground;
                } else if style.is_some_and(|style| style.page.float != Float::None) {
                    // a float is painted as if it were a context of its own (CSS 2, Appendix E,
                    // step 5), after the backgrounds of the blocks
                    local = compiler.pseudo(local, Phase::Float);
                    background = Phase::ContextBackground;
                } else if item || display.is_some_and(Display::is_atomic_inline) {
                    // (step 7)
                    local = compiler.pseudo(local, Phase::Inline);
                    background = Phase::ContextBackground;
                }
            }
            if table {
                compiler.tables.push(Vec::new());
            }
            let is_box = matches!(fragment.kind, FragmentKind::Box { .. });
            if is_box {
                compiler.text.push((local, Vec::new()));
            }

            let is_margin = matches!(fragment.kind, FragmentKind::MarginBox);
            if let (Some(entity), Some(owner)) = (fragment.decoration, fragment.source) {
                let phase = if is_margin { Phase::Margin } else { background };
                compiler.push(local, phase, PaintEntry::Decoration { entity, owner });
                if self
                    .decorations
                    .get(entity)
                    .is_some_and(|decoration| decoration.collapsed.is_some())
                {
                    if let Some(table) = compiler.tables.last_mut() {
                        table.push(entity);
                    }
                }
            }
            if let Some(entity) = fragment.backing {
                let phase = if is_margin {
                    Phase::Margin
                } else {
                    Phase::Inline
                };
                if self.images.get(entity).is_some() {
                    compiler.push(local, phase, PaintEntry::Image(entity));
                }
                if self.graphics.get(entity).is_some() {
                    compiler.push(local, phase, PaintEntry::VectorGraphics(entity));
                }
                if self.paragraphs.get(entity).is_some() {
                    match compiler.text.last_mut() {
                        Some((_, text)) if phase == Phase::Inline => {
                            text.push(PaintEntry::Paragraph(entity))
                        }
                        _ => compiler.push(local, phase, PaintEntry::Paragraph(entity)),
                    }
                }
            }
            self.visit_children(page, Some(id), stacking_context, local, children, compiler);
            if is_box {
                if let Some((context, text)) = compiler.text.pop() {
                    for entry in text {
                        compiler.push(context, Phase::Inline, entry);
                    }
                }
            }
            if table {
                // The collapsed borders are in front of what is inside of the table that is
                // painted with the backgrounds (the blocks in the cells, the nested tables), and
                // behind what follows the table.
                for entity in compiler.tables.pop().unwrap_or_default() {
                    compiler.push(
                        local,
                        Phase::BlockBackground,
                        PaintEntry::CollapsedBorders(entity),
                    );
                }
            }
        }
    }
}

/// Each page can use the compiler independently. The renderer checks emitted command coverage
/// before using its entries, since some generated content still needs finer text ranges.
pub(crate) fn compile(world: &World) -> Vec<PagePlan> {
    let Some(tree) = world.try_fetch::<FragmentTree>() else {
        return Vec::new();
    };
    let effects = world.read_resource::<TransformScopes>();
    let inputs = Inputs {
        tree: &tree,
        styles: world.read_storage(),
        images: world.read_storage(),
        paragraphs: world.read_storage(),
        graphics: world.read_storage(),
        decorations: world.read_storage(),
        positions: world.read_storage(),
        effects: &effects,
        root: world.read_resource::<RootNode>().0,
    };
    tree.roots()
        .enumerate()
        .map(|(page, roots)| inputs.compile_page(page, roots))
        .collect()
}
