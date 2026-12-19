use std::collections::BTreeMap;

use specs::{Component, Entity, HashMapStorage, Join, ReadStorage, World, WorldExt, WriteStorage};

use crate::style::properties::specified::Display;
use crate::tree::{DomRef, TreeLinked};

use super::components::{GoToDestination, NamedDestinations, Position, TextRun};
use crate::PixelLength as Px;

pub(super) fn id(element: &crate::parser::ElementData) -> Option<String> {
    crate::tagging::attribute(element, "id").filter(|id| !id.is_empty())
}

/// The pieces of an inline element in logical order before flattening into a paragraph.
/// This includes generated pieces such as the strut of an empty inline.
///
/// Construction allocates this list only for inline elements with a nonempty `id`.
pub(super) struct InlineSources(pub Vec<Entity>);

impl Component for InlineSources {
    type Storage = HashMapStorage<Self>;
}

#[derive(Clone, Copy)]
struct InlinePoint {
    line: Entity,
    start: usize,
    offset: (Px, Px),
}

/// Marks a text run that can be an anchor and stores its first placed piece relative to its line.
#[derive(Default)]
pub struct InlineAnchor {
    first_piece: Option<InlinePoint>,
}

impl Component for InlineAnchor {
    type Storage = HashMapStorage<Self>;
}

impl InlineAnchor {
    pub(super) fn record(&mut self, line: Entity, start: usize, offset: (Px, Px)) {
        // Lines arrive in logical order, but their bidi pieces arrive in visual order.
        if self
            .first_piece
            .is_none_or(|point| point.line == line && start < point.start)
        {
            self.first_piece = Some(InlinePoint {
                line,
                start,
                offset,
            });
        }
    }
}

pub(super) fn track_inline_anchors(world: &World, dom: &DomRef) {
    let sources = world.read_storage::<InlineSources>();
    let text = world.read_storage::<TextRun>();
    let mut anchors = world.write_storage::<InlineAnchor>();
    for &source in (&sources).join().flat_map(|sources| &sources.0) {
        if text.contains(source) {
            anchors.insert(source, InlineAnchor::default()).unwrap();
        }
    }
    // A display: contents element has its children in its place, including bare text.
    visit_targets(dom, &mut |_, node| {
        if is_contents(node) {
            for child in TreeLinked::children(node) {
                track_contents(&child, &text, &mut anchors);
            }
        }
    });
}

fn track_contents(
    node: &DomRef,
    text: &ReadStorage<TextRun>,
    anchors: &mut WriteStorage<InlineAnchor>,
) {
    if let Some(entity) = node.layout_entity.get().map(|entity| entity.0)
        && text.contains(entity)
    {
        anchors.insert(entity, InlineAnchor::default()).unwrap();
    } else if has_inline_contents(node) {
        for child in TreeLinked::children(node) {
            track_contents(&child, text, anchors);
        }
    }
}

fn visit_targets(node: &DomRef, f: &mut impl FnMut(String, &DomRef)) {
    if let Some(element) = node.clone().into_element_ref()
        && let Some(id) = id(&element)
    {
        f(id, node);
    }
    for child in TreeLinked::children(node) {
        visit_targets(&child, f);
    }
}

fn is_contents(node: &DomRef) -> bool {
    node.style()
        .is_some_and(|style| style.box_.display == Display::Contents)
}

fn has_inline_contents(node: &DomRef) -> bool {
    node.style()
        .is_some_and(|style| matches!(style.box_.display, Display::Inline | Display::Contents))
}

pub(super) fn destinations(world: &World, dom: &DomRef) -> NamedDestinations {
    let positions = world.read_storage::<Position>();
    let text = world.read_storage::<TextRun>();
    let sources = world.read_storage::<InlineSources>();
    let anchors = world.read_storage::<InlineAnchor>();
    let placed = |entity| {
        if let Some(&Position { page, x, y, .. }) = positions.get(entity) {
            return Some(GoToDestination { page, x, y });
        }
        let point = anchors.get(entity)?.first_piece?;
        let &Position { page, x, y, .. } = positions.get(point.line)?;
        Some(GoToDestination {
            page,
            x: x + point.offset.0,
            y: y + point.offset.1,
        })
    };

    let first = |node: &DomRef| {
        let entity = node.layout_entity.get()?.0;
        placed(entity).or_else(|| sources.get(entity)?.0.iter().copied().find_map(placed))
    };

    fn locate(
        node: &DomRef,
        first: &impl Fn(&DomRef) -> Option<GoToDestination>,
    ) -> Option<GoToDestination> {
        first(node).or_else(|| {
            if has_inline_contents(node) {
                TreeLinked::children(node).find_map(|child| locate(&child, first))
            } else {
                None
            }
        })
    }

    // Empty inline boxes between blocks can be discarded without a line. Anchor them to
    // adjacent content in that case, without creating an extra line or a break opportunity.
    let at_block_boundary = |node: &DomRef| {
        let entity = node.layout_entity.get()?.0;
        let InlineSources(pieces) = sources.get(entity)?;
        if !pieces
            .iter()
            .all(|&piece| text.get(piece).is_some_and(|run| run.text.is_empty()))
        {
            return None;
        }
        let locate_sibling = |sibling| locate(&sibling, &first);
        node.following_siblings()
            .find_map(locate_sibling)
            .or_else(|| node.preceding_siblings().find_map(locate_sibling))
            .or_else(|| first(&node.parent()?))
    };

    let mut destinations = BTreeMap::new();
    visit_targets(dom, &mut |id, node| {
        if let Some(destination) = locate(node, &first).or_else(|| at_block_boundary(node)) {
            destinations.entry(id).or_insert(destination);
        }
    });
    NamedDestinations(destinations)
}
