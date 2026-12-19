//! Conversion of umbruch's computed style to Taffy's [`taffy::Style`].

use crate::layout::writing_mode::Flow;
use crate::style::properties::calc::Calc;
use crate::style::properties::computed::{
    BoxSizing, Breadth, ComputedValues, ContentAlignment, FlexDirection, FlexWrap, Float,
    GenericSize, GridAutoFlow, GridPlacement, ItemAlignment, LengthPercentage, SelfAlignment,
    SizingKeyword, TrackEntry, TrackList, TrackSize,
};
use crate::style::properties::specified::{Display, Overflow, PositionSpec};
use taffy::style_helpers::{
    TaffyAuto, TaffyMaxContent, TaffyMinContent, auto, fr, line, max_content, min_content, span,
};

use taffy::geometry::{Rect, Size};
use taffy::style::{
    BoxSizing as TBoxSizing, Dimension, LengthPercentage as TLengthPercentage,
    LengthPercentageAuto, Position,
};

/// The calculation of a value that Taffy can only hold as a `calc()`: a length plus a
/// percentage, or a math function. [`super::tree::calc`] evaluates it.
fn calc_ptr(value: LengthPercentage) -> Option<taffy::CalcHandle> {
    match value {
        LengthPercentage::PixelLength(_) | LengthPercentage::Percentage(_) => None,
        LengthPercentage::Both { length, percentage } => Some(taffy::CalcHandle::from_ptr(
            Calc::linear(length, percentage).as_ptr(),
        )),
        LengthPercentage::Calc(calc) => Some(taffy::CalcHandle::from_ptr(calc.as_ptr())),
    }
}

fn length_percentage(value: LengthPercentage) -> TLengthPercentage {
    match value {
        LengthPercentage::PixelLength(px) => TLengthPercentage::length(px.to_px()),
        LengthPercentage::Percentage(p) => TLengthPercentage::percent(p.0),
        LengthPercentage::Both { .. } | LengthPercentage::Calc(_) => {
            TLengthPercentage::calc(calc_ptr(value).unwrap())
        }
    }
}

/// A gap of a grid or flex container: `normal` is no gap.
fn gap(value: GenericSize) -> TLengthPercentage {
    match value {
        GenericSize::Auto | GenericSize::Keyword(_) => TLengthPercentage::length(0.0),
        GenericSize::LengthPercentage(value) => length_percentage(value),
    }
}

fn length_percentage_auto(value: GenericSize) -> LengthPercentageAuto {
    match value {
        GenericSize::Auto | GenericSize::Keyword(_) => LengthPercentageAuto::auto(),
        GenericSize::LengthPercentage(lp) => match lp {
            LengthPercentage::PixelLength(px) => LengthPercentageAuto::length(px.to_px()),
            LengthPercentage::Percentage(p) => LengthPercentageAuto::percent(p.0),
            LengthPercentage::Both { .. } | LengthPercentage::Calc(_) => {
                LengthPercentageAuto::from(length_percentage(lp))
            }
        },
    }
}

fn dimension(value: GenericSize) -> Dimension {
    match value {
        GenericSize::Auto => Dimension::auto(),
        GenericSize::Keyword(keyword) => match keyword {
            SizingKeyword::MinContent => Dimension::min_content(),
            SizingKeyword::MaxContent => Dimension::max_content(),
            SizingKeyword::FitContent => Dimension::fit_content(),
            SizingKeyword::Stretch => Dimension::stretch(),
        },
        GenericSize::LengthPercentage(lp) => match lp {
            LengthPercentage::PixelLength(px) => Dimension::length(px.to_px()),
            LengthPercentage::Percentage(p) => Dimension::percent(p.0),
            LengthPercentage::Both { .. } | LengthPercentage::Calc(_) => {
                Dimension::from(length_percentage(lp))
            }
        },
    }
}

fn content_alignment(value: ContentAlignment) -> taffy::AlignContent {
    match value {
        ContentAlignment::Normal => taffy::AlignContent::NORMAL,
        ContentAlignment::Start => taffy::AlignContent::START,
        ContentAlignment::End => taffy::AlignContent::END,
        ContentAlignment::FlexStart => taffy::AlignContent::FLEX_START,
        ContentAlignment::FlexEnd => taffy::AlignContent::FLEX_END,
        ContentAlignment::Center => taffy::AlignContent::CENTER,
        ContentAlignment::Stretch => taffy::AlignContent::STRETCH,
        ContentAlignment::SpaceBetween => taffy::AlignContent::SPACE_BETWEEN,
        ContentAlignment::SpaceAround => taffy::AlignContent::SPACE_AROUND,
        ContentAlignment::SpaceEvenly => taffy::AlignContent::SPACE_EVENLY,
    }
}

fn item_alignment(value: ItemAlignment) -> taffy::AlignItems {
    match value {
        ItemAlignment::Normal => taffy::AlignItems::NORMAL,
        ItemAlignment::Stretch => taffy::AlignItems::STRETCH,
        ItemAlignment::Start => taffy::AlignItems::START,
        ItemAlignment::End => taffy::AlignItems::END,
        ItemAlignment::FlexStart => taffy::AlignItems::FLEX_START,
        ItemAlignment::FlexEnd => taffy::AlignItems::FLEX_END,
        ItemAlignment::Center => taffy::AlignItems::CENTER,
        ItemAlignment::Baseline => taffy::AlignItems::BASELINE,
    }
}

/// `auto` is `None`: the item takes the `align-items`/`justify-items` of its container.
pub(super) fn self_alignment(value: SelfAlignment) -> Option<taffy::AlignSelf> {
    Some(match value {
        SelfAlignment::Auto => return None,
        SelfAlignment::Normal => taffy::AlignItems::NORMAL,
        SelfAlignment::Stretch => taffy::AlignItems::STRETCH,
        // `resolve_self_alignment` turns these into one of the others for the container
        SelfAlignment::Start | SelfAlignment::SelfStart | SelfAlignment::Left => {
            taffy::AlignItems::START
        }
        SelfAlignment::End | SelfAlignment::SelfEnd | SelfAlignment::Right => {
            taffy::AlignItems::END
        }
        SelfAlignment::FlexStart => taffy::AlignItems::FLEX_START,
        SelfAlignment::FlexEnd => taffy::AlignItems::FLEX_END,
        SelfAlignment::Center => taffy::AlignItems::CENTER,
        SelfAlignment::Baseline | SelfAlignment::FirstBaseline(_) => taffy::AlignItems::BASELINE,
        SelfAlignment::LastBaseline(_) => taffy::AlignItems::END,
    })
}

fn breadth<T>(size: Breadth) -> T
where
    T: TaffyAuto
        + TaffyMinContent
        + TaffyMaxContent
        + taffy::style_helpers::FromLength
        + taffy::style_helpers::FromPercent
        + taffy::style_helpers::FromFr
        + From<TLengthPercentage>,
{
    match size {
        Breadth::Auto => auto(),
        Breadth::MinContent => min_content(),
        Breadth::MaxContent => max_content(),
        Breadth::Fraction(value) => fr(value),
        Breadth::Length(value) => T::from(length_percentage(value)),
    }
}

fn track_size(size: TrackSize) -> taffy::TrackSizingFunction {
    match size {
        TrackSize::Breadth(b) => breadth(b),
        TrackSize::MinMax(min, max) => taffy::MinMax {
            // A flexible minimum is not valid; the parser does not let it through
            min: match min {
                Breadth::Fraction(_) => taffy::MinTrackSizingFunction::auto(),
                Breadth::Auto => taffy::MinTrackSizingFunction::auto(),
                Breadth::MinContent => taffy::MinTrackSizingFunction::min_content(),
                Breadth::MaxContent => taffy::MinTrackSizingFunction::max_content(),
                Breadth::Length(value) => {
                    taffy::MinTrackSizingFunction::from(length_percentage(value))
                }
            },
            max: breadth(max),
        },
        TrackSize::FitContent(limit) => taffy::MinMax {
            min: taffy::MinTrackSizingFunction::auto(),
            max: match limit {
                LengthPercentage::Percentage(p) => {
                    taffy::MaxTrackSizingFunction::fit_content_percent(p.0)
                }
                LengthPercentage::PixelLength(px) => {
                    taffy::MaxTrackSizingFunction::fit_content_px(px.to_px())
                }
                LengthPercentage::Both { .. } | LengthPercentage::Calc(_) => {
                    taffy::MaxTrackSizingFunction::fit_content_calc(calc_ptr(limit).unwrap())
                }
            },
        },
    }
}

/// The tracks that `grid-auto-rows` and `grid-auto-columns` repeat (no `repeat()` there).
fn auto_track_list(list: &TrackList) -> Vec<taffy::TrackSizingFunction> {
    list.0
        .iter()
        .filter_map(|entry| match entry {
            TrackEntry::Size(size) => Some(track_size(*size)),
            TrackEntry::AutoRepeat { .. } => None,
        })
        .collect()
}

fn track_list(list: &TrackList) -> Vec<taffy::GridTemplateComponent<String>> {
    list.0
        .iter()
        .map(|entry| match entry {
            TrackEntry::Size(size) => taffy::GridTemplateComponent::Single(track_size(*size)),
            TrackEntry::AutoRepeat { fit, tracks } => {
                taffy::GridTemplateComponent::Repeat(taffy::GridTemplateRepetition {
                    count: if *fit {
                        taffy::RepetitionCount::AutoFit
                    } else {
                        taffy::RepetitionCount::AutoFill
                    },
                    tracks: tracks.iter().map(|&t| track_size(t)).collect(),
                    line_names: Vec::new(),
                })
            }
        })
        .collect()
}

fn grid_placement(value: GridPlacement) -> taffy::GridPlacement<String> {
    match value {
        GridPlacement::Auto => taffy::GridPlacement::Auto,
        GridPlacement::Line(index) => line(index),
        GridPlacement::Span(count) => span(count),
    }
}

/// Whether the box is taken out of the flow (`position: absolute`).
pub fn is_out_of_flow(style: &ComputedValues) -> bool {
    style.box_.position == PositionSpec::Absolute
}

/// The Taffy style of a box.
///
/// Inline-level boxes never reach Taffy as nodes of their own: inline content is measured as a
/// whole by the box it is in, and `inline-block` boxes are laid out as block containers of their
/// own and then placed on a line.
pub fn taffy_style(style: &ComputedValues) -> taffy::Style {
    physical_style(style)
}

/// The Taffy style of a box in the logical axes of `flow`: Taffy lays out the inline axis as
/// `x` (width) and the block axis as `y` (height), so the physical sizes, margins, padding,
/// borders and insets of a style in a vertical writing mode are turned around (see
/// [`crate::layout::writing_mode`]).
pub fn taffy_style_in(style: &ComputedValues, flow: Flow) -> taffy::Style {
    let mut taffy = physical_style(style);
    if flow.is_vertical() {
        taffy.size = Size {
            width: taffy.size.height,
            height: taffy.size.width,
        };
        taffy.min_size = Size {
            width: taffy.min_size.height,
            height: taffy.min_size.width,
        };
        taffy.max_size = Size {
            width: taffy.max_size.height,
            height: taffy.max_size.width,
        };
        taffy.margin = flow.edges_to_logical(taffy.margin);
        taffy.padding = flow.edges_to_logical(taffy.padding);
        taffy.border = flow.edges_to_logical(taffy.border);
        taffy.inset = flow.edges_to_logical(taffy.inset);
        taffy.overflow = taffy::geometry::Point {
            x: taffy.overflow.y,
            y: taffy.overflow.x,
        };
        taffy.aspect_ratio = taffy.aspect_ratio.map(|ratio| 1.0 / ratio);
    }
    taffy
}

fn physical_style(style: &ComputedValues) -> taffy::Style {
    let pos = &style.position;
    let box_ = &style.box_;
    let layout = &style.layout;
    let display = match box_.display {
        Display::None | Display::Contents | Display::TableColumn | Display::TableColumnGroup => {
            taffy::Display::None
        }
        Display::Block | Display::ListItem | Display::Inline | Display::InlineBlock => {
            taffy::Display::Block
        }
        Display::Flex | Display::InlineFlex => taffy::Display::Flex,
        Display::Grid | Display::InlineGrid => taffy::Display::Grid,
        // A table is laid out as a grid (see `tree::UmbruchTree::build_table`). The internal
        // table boxes are no Taffy nodes of their own, except for cells and captions, which are
        // block containers.
        Display::Table | Display::InlineTable => taffy::Display::Grid,
        Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup
        | Display::TableRow
        | Display::TableCell
        | Display::TableCaption => taffy::Display::Block,
    };
    let is_table = box_.display.is_table();
    let mut gap = Size {
        width: gap(layout.column_gap),
        height: gap(layout.row_gap),
    };
    if is_table {
        // https://www.w3.org/TR/CSS22/tables.html#separated-borders
        gap = Size {
            width: TLengthPercentage::length(style.text.border_spacing.horizontal.to_px()),
            height: TLengthPercentage::length(style.text.border_spacing.vertical.to_px()),
        };
    }
    // Tables are always laid out as `box-sizing: border-box` (their `width` includes the border
    // and padding). Everything else follows the `box-sizing` property.
    let box_sizing = match box_.box_sizing {
        BoxSizing::ContentBox => TBoxSizing::ContentBox,
        BoxSizing::BorderBox => TBoxSizing::BorderBox,
    };
    // a box that is a scroll container has the automatic minimum size 0 as a flex or grid item,
    // and (`hidden`, `scroll` and `auto`, not `clip`) starts a block formatting context
    let (overflow_x, overflow_y) = box_.overflow();
    let overflow = |value: Overflow| match value {
        Overflow::Visible => taffy::Overflow::Visible,
        Overflow::Clip => taffy::Overflow::Clip,
        Overflow::Hidden | Overflow::Scroll | Overflow::Auto => taffy::Overflow::Hidden,
    };
    taffy::Style {
        overflow: taffy::geometry::Point {
            x: overflow(overflow_x),
            y: overflow(overflow_y),
        },
        display,
        flex_direction: match layout.flex_direction {
            FlexDirection::Row => taffy::FlexDirection::Row,
            FlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
            FlexDirection::Column => taffy::FlexDirection::Column,
            FlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
        },
        flex_wrap: match layout.flex_wrap {
            FlexWrap::Nowrap => taffy::FlexWrap::NoWrap,
            FlexWrap::Wrap => taffy::FlexWrap::Wrap,
            FlexWrap::WrapReverse => taffy::FlexWrap::WrapReverse,
        },
        flex_grow: layout.flex_grow,
        flex_shrink: layout.flex_shrink,
        flex_basis: dimension(layout.flex_basis),
        justify_content: content_alignment(layout.justify_content),
        align_content: content_alignment(layout.align_content),
        justify_items: item_alignment(layout.justify_items),
        align_items: item_alignment(layout.align_items),
        justify_self: self_alignment(layout.justify_self),
        // `left` and `right` are not valid for `align-self`: it is as if it was not set
        align_self: self_alignment(match layout.align_self {
            SelfAlignment::Left | SelfAlignment::Right => SelfAlignment::Auto,
            value => value,
        }),
        gap,
        // a table is as wide as its contents in block layout instead of filling its container
        item_is_table: is_table,
        grid_template_columns: track_list(&layout.grid_template_columns),
        grid_template_rows: track_list(&layout.grid_template_rows),
        grid_auto_columns: auto_track_list(&layout.grid_auto_columns),
        grid_auto_rows: auto_track_list(&layout.grid_auto_rows),
        grid_auto_flow: match layout.grid_auto_flow {
            GridAutoFlow::Row => taffy::GridAutoFlow::Row,
            GridAutoFlow::Column => taffy::GridAutoFlow::Column,
        },
        grid_column: taffy::Line {
            start: grid_placement(layout.grid_column_start),
            end: grid_placement(layout.grid_column_end),
        },
        grid_row: taffy::Line {
            start: grid_placement(layout.grid_row_start),
            end: grid_placement(layout.grid_row_end),
        },
        box_sizing,
        // The ratio gives the size of one side from the other: with a length on both sides there
        // is nothing to give.
        aspect_ratio: box_.aspect_ratio.ratio.filter(|_| {
            use crate::style::properties::computed::{GenericSize, LengthPercentage};
            let length = |size: GenericSize| {
                matches!(
                    size,
                    GenericSize::LengthPercentage(LengthPercentage::PixelLength(_))
                )
            };
            !(length(pos.width) && length(pos.height))
        }),
        clear: match style.page.clear {
            crate::style::properties::computed::Clear::None => taffy::Clear::None,
            crate::style::properties::computed::Clear::Left => taffy::Clear::Left,
            crate::style::properties::computed::Clear::Right => taffy::Clear::Right,
            crate::style::properties::computed::Clear::Both => taffy::Clear::Both,
        },
        float: match style.page.float {
            Float::Left => taffy::Float::Left,
            Float::Right => taffy::Float::Right,
            _ => taffy::Float::None,
        },
        position: match style.box_.position {
            PositionSpec::Static => Position::Static,
            PositionSpec::Relative | PositionSpec::Sticky => Position::Relative,
            PositionSpec::Absolute | PositionSpec::Fixed => Position::Absolute,
        },
        inset: Rect {
            left: length_percentage_auto(pos.left),
            right: length_percentage_auto(pos.right),
            top: length_percentage_auto(pos.top),
            bottom: length_percentage_auto(pos.bottom),
        },
        size: Size {
            width: dimension(pos.width),
            height: dimension(pos.height),
        },
        // `auto` is the initial value of `min-*`, which Taffy treats as zero for block boxes, and
        // is used for `max-*: none` (no limit).
        min_size: Size {
            width: length_percentage_auto(pos.min_width),
            height: length_percentage_auto(pos.min_height),
        },
        max_size: Size {
            width: length_percentage_auto(pos.max_width),
            height: length_percentage_auto(pos.max_height),
        },
        margin: Rect {
            left: length_percentage_auto(style.margin.margin_left),
            right: length_percentage_auto(style.margin.margin_right),
            top: length_percentage_auto(style.margin.margin_top),
            bottom: length_percentage_auto(style.margin.margin_bottom),
        },
        padding: Rect {
            left: length_percentage(pos.padding_left.length_percentage()),
            right: length_percentage(pos.padding_right.length_percentage()),
            top: length_percentage(pos.padding_top.length_percentage()),
            bottom: length_percentage(pos.padding_bottom.length_percentage()),
        },
        border: Rect {
            left: TLengthPercentage::length(pos.used_border_left_width().to_px()),
            right: TLengthPercentage::length(pos.used_border_right_width().to_px()),
            top: TLengthPercentage::length(pos.used_border_top_width().to_px()),
            bottom: TLengthPercentage::length(pos.used_border_bottom_width().to_px()),
        },
        ..taffy::Style::DEFAULT
    }
}
