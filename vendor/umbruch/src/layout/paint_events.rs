//! The page plan: what a page paints, in the order of CSS painting (made by `stacking`).

use specs::Entity;

/// References existing components; no graphics commands or text are copied into the plan.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum PaintEntry {
    /// Page style and propagated canvas background, when present.
    PageBackground,
    CanvasBackground,
    Decoration {
        entity: Entity,
        owner: Entity,
    },
    /// The borders of a part of a table with collapsing borders, which are in front of what the
    /// table contains that is painted with the backgrounds.
    CollapsedBorders(Entity),
    Image(Entity),
    Paragraph(Entity),
    VectorGraphics(Entity),
    BeginScope(Entity),
    EndScope(Entity),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum PaintKind {
    Decoration,
    CollapsedBorders,
    Image,
    Paragraph,
    VectorGraphics,
}

#[derive(Debug, Default)]
pub struct PagePlan {
    pub entries: Vec<PaintEntry>,
}
