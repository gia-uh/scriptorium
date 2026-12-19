//! The collapsing border model of tables (`border-collapse: collapse`).
//!
//! The borders of adjacent cells, rows, row groups, columns, column groups and the table are
//! resolved into one border per edge of the table grid: the widest border wins; between borders
//! of the same width, `double` wins over `solid`, `dashed`, `dotted`, `ridge`, `outset`, `groove`
//! and `inset` (in this order); the one of a cell wins over the one of a row, which wins over
//! a row group, a column, a column group and then the table; between borders of the same kind, the one
//! further to the top and to the left (to the right in right-to-left tables) wins. A border
//! with the style `hidden` wins over all others, and leaves no border.
//!
//! For the layout, each cell has half of the width of the borders on its edges as its border
//! (the widest one if an edge of a spanning cell borders several others) and the table half of
//! its outer borders; there is no `border-spacing` and the table has no padding.
//!
//! Each border is painted once, with its full width centered on the grid line, by one of the
//! cells next to it: a cell paints its top and left (start) borders, and its bottom and right
//! borders where there is no cell next to them. The table, its rows and groups paint none.
//! Painting the halves of a border by both cells would leave a hairline seam between them in
//! many PDF viewers.
//!
//! https://www.w3.org/TR/CSS22/tables.html#collapsing-borders

use taffy::style::LengthPercentage as TLengthPercentage;
use taffy::tree::NodeId;

use crate::layout::components::{CollapsedEdge, EdgeValues};
use crate::layout::inline_size::decoration_colors;
use crate::style::properties::computed::{ComputedValues, PaintColor, PixelLength as Px};
use crate::style::properties::specified::{BorderCollapse, BorderStyle, Direction};

use super::tree::UmbruchTree;

/// A cell placed in the table grid: `(cell, row, column, rows, columns)`, with the column in
/// logical order (the first column is at the right in a right-to-left table).
pub(super) type Placement = (NodeId, usize, usize, usize, usize);

/// A row or row group with the rows it spans (`start..end`).
pub(super) struct Part {
    pub node: NodeId,
    pub is_row: bool,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    Table,
    ColumnGroup,
    Column,
    RowGroup,
    Row,
    Cell,
}

#[derive(Clone, Copy, Default)]
struct Border {
    width: Px,
    color: Option<PaintColor>,
    style: BorderStyle,
}

/// Collects the borders that meet on an edge and picks the winner. The candidates are added in
/// the order of preference among borders of the same width and origin.
#[derive(Default)]
struct Candidates {
    /// The width, the rank of the style, the origin, the color and the style of the best one.
    best: Option<(Px, u8, Origin, PaintColor, BorderStyle)>,
    hidden: bool,
}

impl Candidates {
    fn add(&mut self, (width, color, style): (Px, PaintColor, BorderStyle), origin: Origin) {
        self.hidden |= style == BorderStyle::Hidden;
        let rank = style.collapse_rank();
        let better = match self.best {
            None => true,
            Some((best_width, best_rank, best_origin, _, _)) => {
                (width, rank, origin) > (best_width, best_rank, best_origin)
            }
        };
        if better {
            self.best = Some((width, rank, origin, color, style));
        }
    }

    fn border(&self) -> Border {
        match self.best {
            Some((width, _, _, color, style)) if width > Px::ZERO && !self.hidden => Border {
                width,
                color: Some(color),
                style,
            },
            _ => Border::default(),
        }
    }
}

#[derive(Clone, Copy)]
enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

fn border_of_style(style: Option<&ComputedValues>, side: Side) -> (Px, PaintColor, BorderStyle) {
    let Some(style) = style else {
        return (Px::ZERO, PaintColor::transparent(), BorderStyle::None);
    };
    let colors = decoration_colors(style).border_color;
    let position = &style.position;
    match side {
        Side::Top => (
            position.used_border_top_width(),
            colors.top,
            position.border_top_style,
        ),
        Side::Bottom => (
            position.used_border_bottom_width(),
            colors.bottom,
            position.border_bottom_style,
        ),
        Side::Left => (
            position.used_border_left_width(),
            colors.left,
            position.border_left_style,
        ),
        Side::Right => (
            position.used_border_right_width(),
            colors.right,
            position.border_right_style,
        ),
    }
}

impl UmbruchTree<'_, '_> {
    /// Whether the table has `border-collapse: collapse`.
    pub(super) fn has_collapsed_borders(&self, table: NodeId) -> bool {
        self.computed_values
            .get(self.node(table).entity)
            .is_some_and(|style| style.text.border_collapse == BorderCollapse::Collapse)
    }

    /// The width and color of the border of a box on one side.
    fn border_of(&self, id: NodeId, side: Side) -> (Px, PaintColor, BorderStyle) {
        border_of_style(self.computed_values.get(self.node(id).entity), side)
    }

    /// Resolves the borders of a table with collapsing borders, gives its cells and the table
    /// their (half) border widths for the layout and stores the borders to paint in the nodes.
    pub(super) fn collapse_borders(
        &mut self,
        table: NodeId,
        placements: &[Placement],
        parts: &[Part],
        rows: usize,
        columns: usize,
    ) {
        if rows == 0 || columns == 0 {
            return;
        }
        let rtl = self
            .computed_values
            .get(self.node(table).entity)
            .is_some_and(|style| style.text.direction == Direction::Rtl);
        // the cells with physical columns (from the left)
        let cells: Vec<Placement> = placements
            .iter()
            .map(|&(cell, row, column, row_span, column_span)| {
                let column = if rtl {
                    columns - column - column_span
                } else {
                    column
                };
                (cell, row, column, row_span, column_span)
            })
            .collect();
        let mut owner = vec![vec![None; columns]; rows];
        for (index, &(_, row, column, row_span, column_span)) in cells.iter().enumerate() {
            for slot_row in &mut owner[row..row + row_span] {
                for slot in &mut slot_row[column..column + column_span] {
                    *slot = Some(index);
                }
            }
        }
        let owner_at = |row: usize, column: usize| owner.get(row).and_then(|r| r[column]);
        let row_of = |index: usize| {
            parts
                .iter()
                .find(|part| part.is_row && part.start == index)
                .map(|part| part.node)
        };
        let group_of = |index: usize| {
            parts
                .iter()
                .find(|part| !part.is_row && part.start <= index && index < part.end)
        };

        let table_columns = self.table_columns.get(self.node(table).entity);
        let mut tracks: Vec<_> = table_columns
            .into_iter()
            .flat_map(|table| &table.columns)
            .flat_map(|column| std::iter::repeat_n(Some(column), usize::from(column.span)))
            .take(columns)
            .collect();
        tracks.resize(columns, None);
        if rtl {
            tracks.reverse();
        }
        let group_of_track = |track: usize| {
            tracks
                .get(track)
                .copied()
                .flatten()
                .and_then(|track| track.group)
        };
        let group_style = |group: usize| table_columns.map(|table| &table.groups[group]);

        // the horizontal borders above row `r` (`horizontal[r][c]`, `r` up to `rows`) and the
        // vertical borders left of column `c` (`vertical[r][c]`, `c` up to `columns`)
        let mut horizontal = vec![vec![Border::default(); columns]; rows + 1];
        for (r, borders) in horizontal.iter_mut().enumerate() {
            for (c, border) in borders.iter_mut().enumerate() {
                let above = r.checked_sub(1).and_then(|r| owner_at(r, c));
                let below = (r < rows).then(|| owner_at(r, c)).flatten();
                if above.is_some() && above == below {
                    // inside a cell that spans rows
                    continue;
                }
                let mut candidates = Candidates::default();
                if let Some(index) = above {
                    candidates.add(self.border_of(cells[index].0, Side::Bottom), Origin::Cell);
                }
                if let Some(index) = below {
                    candidates.add(self.border_of(cells[index].0, Side::Top), Origin::Cell);
                }
                if let Some(row) = r.checked_sub(1).and_then(row_of) {
                    candidates.add(self.border_of(row, Side::Bottom), Origin::Row);
                }
                if let Some(row) = (r < rows).then(|| row_of(r)).flatten() {
                    candidates.add(self.border_of(row, Side::Top), Origin::Row);
                }
                if let Some(group) = r.checked_sub(1).and_then(group_of) {
                    if group.end == r {
                        candidates.add(self.border_of(group.node, Side::Bottom), Origin::RowGroup);
                    }
                }
                if let Some(group) = (r < rows).then(|| group_of(r)).flatten() {
                    if group.start == r {
                        candidates.add(self.border_of(group.node, Side::Top), Origin::RowGroup);
                    }
                }
                if r == 0 || r == rows {
                    let side = if r == 0 { Side::Top } else { Side::Bottom };
                    if let Some(track) = tracks[c] {
                        candidates.add(border_of_style(track.style.as_ref(), side), Origin::Column);
                    }
                    if let Some(group) = group_of_track(c) {
                        candidates.add(
                            border_of_style(group_style(group), side),
                            Origin::ColumnGroup,
                        );
                    }
                }
                if r == 0 {
                    candidates.add(self.border_of(table, Side::Top), Origin::Table);
                }
                if r == rows {
                    candidates.add(self.border_of(table, Side::Bottom), Origin::Table);
                }
                *border = candidates.border();
            }
        }
        let mut vertical = vec![vec![Border::default(); columns + 1]; rows];
        for (r, borders) in vertical.iter_mut().enumerate() {
            for (c, border) in borders.iter_mut().enumerate() {
                let left = c.checked_sub(1).and_then(|c| owner_at(r, c));
                let right = (c < columns).then(|| owner_at(r, c)).flatten();
                if left.is_some() && left == right {
                    continue;
                }
                // the border further to the start wins between borders of the same kind
                let mut sides = [
                    left.map(|index| (index, Side::Right)),
                    right.map(|index| (index, Side::Left)),
                ];
                if rtl {
                    sides.reverse();
                }
                let mut candidates = Candidates::default();
                for (index, side) in sides.into_iter().flatten() {
                    candidates.add(self.border_of(cells[index].0, side), Origin::Cell);
                }
                let left_track = c.checked_sub(1);
                let right_track = (c < columns).then_some(c);
                let mut track_sides = [(left_track, Side::Right), (right_track, Side::Left)];
                if rtl {
                    track_sides.reverse();
                }
                let groups_differ =
                    left_track.and_then(group_of_track) != right_track.and_then(group_of_track);
                for (track, side) in track_sides {
                    if let Some(track) = track.and_then(|track| tracks[track]) {
                        candidates.add(border_of_style(track.style.as_ref(), side), Origin::Column);
                        if groups_differ && let Some(group) = track.group {
                            candidates.add(
                                border_of_style(group_style(group), side),
                                Origin::ColumnGroup,
                            );
                        }
                    }
                }
                let outer = if c == 0 {
                    Some(Side::Left)
                } else if c == columns {
                    Some(Side::Right)
                } else {
                    None
                };
                if let Some(side) = outer {
                    if let Some(row) = row_of(r) {
                        candidates.add(self.border_of(row, side), Origin::Row);
                    }
                    if let Some(group) = group_of(r) {
                        candidates.add(self.border_of(group.node, side), Origin::RowGroup);
                    }
                    candidates.add(self.border_of(table, side), Origin::Table);
                }
                *border = candidates.border();
            }
        }

        let widest = |borders: &mut dyn Iterator<Item = Border>| {
            borders.fold(Border::default(), |widest, border| {
                if border.width > widest.width {
                    border
                } else {
                    widest
                }
            })
        };
        // half of the widest of the borders meeting at a corner of the grid, by which the
        // borders across them are extended
        let horizontal_at = |r: usize, c: usize| {
            let left = c
                .checked_sub(1)
                .map_or(Px::ZERO, |c| horizontal[r][c].width);
            let right = horizontal[r].get(c).map_or(Px::ZERO, |border| border.width);
            left.max(right) / 2
        };
        let vertical_at = |r: usize, c: usize| {
            let above = r.checked_sub(1).map_or(Px::ZERO, |r| vertical[r][c].width);
            let below = vertical.get(r).map_or(Px::ZERO, |borders| borders[c].width);
            above.max(below) / 2
        };
        let edge = |border: Border, paint: bool, extend_start: Px, extend_end: Px| CollapsedEdge {
            width: border.width,
            color: border.color.unwrap_or(PaintColor::transparent()),
            style: border.style,
            paint: paint && border.width > Px::ZERO,
            extend_start,
            extend_end,
        };

        for &(cell, row, column, row_span, column_span) in &cells {
            let (bottom_row, right_column) = (row + row_span, column + column_span);
            let top = widest(&mut horizontal[row][column..right_column].iter().copied());
            let bottom = widest(&mut horizontal[bottom_row][column..right_column].iter().copied());
            let left = widest(&mut vertical[row..bottom_row].iter().map(|r| r[column]));
            let right = widest(&mut vertical[row..bottom_row].iter().map(|r| r[right_column]));
            let paint_bottom = bottom_row == rows || owner_at(bottom_row, column).is_none();
            let paint_right = right_column == columns || owner_at(row, right_column).is_none();
            let edges = EdgeValues {
                top: edge(
                    top,
                    true,
                    vertical_at(row, column),
                    vertical_at(row, right_column),
                ),
                bottom: edge(
                    bottom,
                    paint_bottom,
                    vertical_at(bottom_row, column),
                    vertical_at(bottom_row, right_column),
                ),
                left: edge(
                    left,
                    true,
                    horizontal_at(row, column),
                    horizontal_at(bottom_row, column),
                ),
                right: edge(
                    right,
                    paint_right,
                    horizontal_at(row, right_column),
                    horizontal_at(bottom_row, right_column),
                ),
            };
            let node = self.node_mut(cell);
            node.collapsed = Some(edges);
            node.style.border = taffy::geometry::Rect {
                top: TLengthPercentage::length((top.width / 2).to_px()),
                bottom: TLengthPercentage::length((bottom.width / 2).to_px()),
                left: TLengthPercentage::length((left.width / 2).to_px()),
                right: TLengthPercentage::length((right.width / 2).to_px()),
            };
        }

        let outer_width =
            |borders: &mut dyn Iterator<Item = Border>| (widest(borders).width / 2).to_px();
        let table_border = taffy::geometry::Rect {
            top: TLengthPercentage::length(outer_width(&mut horizontal[0].iter().copied())),
            bottom: TLengthPercentage::length(outer_width(&mut horizontal[rows].iter().copied())),
            left: TLengthPercentage::length(outer_width(&mut vertical.iter().map(|r| r[0]))),
            right: TLengthPercentage::length(outer_width(&mut vertical.iter().map(|r| r[columns]))),
        };
        let nothing = Some(EdgeValues::all(CollapsedEdge::default()));
        let node = self.node_mut(table);
        node.style.border = table_border;
        node.style.padding = taffy::geometry::Rect {
            top: TLengthPercentage::length(0.0),
            bottom: TLengthPercentage::length(0.0),
            left: TLengthPercentage::length(0.0),
            right: TLengthPercentage::length(0.0),
        };
        node.style.gap = taffy::geometry::Size {
            width: TLengthPercentage::length(0.0),
            height: TLengthPercentage::length(0.0),
        };
        node.collapsed = nothing;
        for part in parts {
            self.node_mut(part.node).collapsed = nothing;
        }
    }
}
