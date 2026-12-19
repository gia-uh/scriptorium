//! Headers and footers: the margin boxes of `@page` rules.
//!
//! The margin boxes are resolved once ([`MarginBoxes`]) and painted onto every page after
//! pagination ([`MarginBoxPaint`]), when the number of pages is known.
//!
//! The top, bottom and corner boxes lay out text on a single line inside their content area.

use super::FontMap;
use super::components::{
    Decoration, EdgeValues, GraphicsOp, PageGeometry, PaintMarginBox, PaintMarginBoxes, Paragraph,
    PlacedColorGlyph, Position, TextFace, TextOperator, VectorGraphics, ZIndex,
};
use super::inline::{ShapedLine, decoration_lines, shape_line};
use super::inline_size::decoration_colors;
use super::pages::{PageContext, PageMargins, Pages, Scope, normalize};
use crate::style::counter_style::{CounterStyleRef, CounterStyles};
use crate::style::parse::{ContentItem, CounterName, MarginBoxKind, PageLabelSpec, StringSelector};
use crate::style::properties::computed::{
    ComputedValues, GenericSize, Language, PixelLength as Px, TextAlign, VerticalAlign,
};
use crate::style::properties::generated::CounterList;
use crate::style::properties::specified::TextTransform;
use specs::{Entities, Read, ReadExpect, System, WriteStorage};
use std::collections::HashMap;
use std::sync::Arc;

/// A margin box whose style and font are resolved.
#[derive(Debug, Clone)]
pub struct ResolvedMarginBox {
    pub kind: MarginBoxKind,
    pub content: Vec<ContentItem>,
    /// What the text is set in. Its fallback fonts are the ones of every cluster: the text is
    /// put together when the number of the page is known.
    pub face: TextFace,
    pub text_transform: TextTransform,
    pub lang: Language,
    pub text_align: TextAlign,
    pub style: ComputedValues,
}

fn resolve_length(size: GenericSize, available: Px) -> Option<Px> {
    match size {
        GenericSize::LengthPercentage(length) => Some(length.absolute(available)),
        _ => None,
    }
}

impl ResolvedMarginBox {
    fn layout(&self, area: Position) -> (Position, Decoration) {
        use MarginBoxKind::*;

        let style = &self.style.position;
        let margin = &self.style.margin;
        let mut decoration = decoration_colors(&self.style);
        decoration.border = EdgeValues {
            top: style.used_border_top_width(),
            bottom: style.used_border_bottom_width(),
            left: style.used_border_left_width(),
            right: style.used_border_right_width(),
        };
        decoration.padding = EdgeValues {
            top: style.padding_top.absolute(area.height),
            bottom: style.padding_bottom.absolute(area.height),
            left: style.padding_left.absolute(area.width),
            right: style.padding_right.absolute(area.width),
        };

        let left = resolve_length(margin.margin_left, area.width).unwrap_or_default()
            + decoration.padding.left
            + decoration.border.left;
        let right = resolve_length(margin.margin_right, area.width).unwrap_or_default()
            + decoration.padding.right
            + decoration.border.right;
        let width = resolve_length(style.width, area.width)
            .unwrap_or(area.width - left - right)
            .max(Px(0.0));
        let spare_width = area.width - left - width - right;
        let offset = match self.kind {
            TopCenter | BottomCenter => spare_width / 2.0,
            TopRight | BottomRight | TopRightCorner | BottomRightCorner => spare_width,
            _ => Px(0.0),
        };

        let inset_top = decoration.padding.top + decoration.border.top;
        let inset_bottom = decoration.padding.bottom + decoration.border.bottom;
        let margin_top = resolve_length(margin.margin_top, area.height);
        let margin_bottom = resolve_length(margin.margin_bottom, area.height);
        let top = margin_top.unwrap_or_default();
        let available = area.height - inset_top - inset_bottom;
        let (top, height) = match resolve_length(style.height, area.height) {
            None => (
                top,
                (available - top - margin_bottom.unwrap_or_default()).max(Px(0.0)),
            ),
            Some(height) => {
                let height = height.max(Px(0.0));
                let remaining = available - height;
                let top = match (margin_top, margin_bottom) {
                    (None, None) => remaining.max(Px(0.0)) / 2.0,
                    (None, Some(bottom)) => (remaining - bottom).max(Px(0.0)),
                    (Some(top), None) => top,
                    // The fixed dimension is over-constrained. Adjust the outside margin.
                    (Some(_), Some(bottom)) if self.is_header() => remaining - bottom,
                    (Some(top), Some(_)) => top,
                };
                (top, height)
            }
        };

        let content = Position {
            x: area.x + offset + left,
            y: area.y + top + inset_top,
            width,
            height,
            ..area
        };
        (content, decoration)
    }

    fn text_position(&self, content: Position, width: Px, height: Px, rtl: bool) -> Position {
        let x = match self.text_align.resolve(rtl) {
            TextAlign::Center => (content.width - width) / 2.0,
            TextAlign::Right => content.width - width,
            _ => Px(0.0),
        };
        let y = match self.style.box_.vertical_align {
            VerticalAlign::Baseline | VerticalAlign::Middle => (content.height - height) / 2.0,
            VerticalAlign::Bottom => content.height - height,
            _ => Px(0.0),
        };
        Position {
            x: content.x + x,
            y: content.y + y,
            width,
            height,
            ..content
        }
    }

    fn is_header(&self) -> bool {
        use MarginBoxKind::*;
        matches!(
            self.kind,
            TopLeft | TopCenter | TopRight | TopLeftCorner | TopRightCorner
        )
    }

    /// The margins, borders and padding to the left and right of the content, for a box in a
    /// row that is `available` wide.
    fn horizontal_extras(&self, available: Px) -> Px {
        let style = &self.style.position;
        let margin = &self.style.margin;
        resolve_length(margin.margin_left, available).unwrap_or_default()
            + resolve_length(margin.margin_right, available).unwrap_or_default()
            + style.padding_left.absolute(available)
            + style.padding_right.absolute(available)
            + style.used_border_left_width()
            + style.used_border_right_width()
    }

    /// The `width` of the box if it is not `auto`.
    fn fixed_width(&self, available: Px) -> Option<Px> {
        resolve_length(self.style.position.width, available)
    }
}

/// A box of the row of the left, centre and right boxes of the top or the bottom of a page: the
/// outer widths that it wants (the margins, border and padding included).
#[derive(Debug, Clone, Copy, PartialEq)]
struct RowEntry {
    /// The width if it is not `auto`.
    fixed: Option<Px>,
    /// The width of the text on one line.
    max: Px,
    /// The width of the longest word of the text.
    min: Px,
}

/// The widths of the text on one line and of its longest word.
fn text_widths(
    text: &str,
    font: &crate::layout::text::font::Font,
    face: &TextFace,
    rtl: bool,
) -> (Px, Px) {
    if text.is_empty() {
        return (Px::ZERO, Px::ZERO);
    }
    let longest = text
        .split(' ')
        .filter(|word| !word.is_empty())
        .map(|word| shape_line(word, font, face, rtl).width)
        .fold(Px::ZERO, |a, b| if b > a { b } else { a });
    (shape_line(text, font, face, rtl).width, longest)
}

/// Breaks `text` into lines of at most `width` at the spaces, as far as the words allow. A word
/// that is wider than a line has a line to itself.
fn wrap_text(text: &str, width: Px, mut measure: impl FnMut(&str) -> Px) -> Vec<String> {
    let mut lines: Vec<String> = vec![];
    let space = measure(" ");
    let mut current = String::new();
    let mut used = Px::ZERO;
    for word in text.split(' ').filter(|word| !word.is_empty()) {
        let word_width = measure(word);
        if current.is_empty() {
            current.push_str(word);
            used = word_width;
        } else if used + space + word_width <= width {
            current.push(' ');
            current.push_str(word);
            used = used + space + word_width;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
            used = word_width;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

/// Shares `available` between `entries` the way CSS Paged Media 3 (5.3.2.2) does for boxes with
/// `width: auto`: each gets what its text needs, and the space that is left or missing is
/// shared in proportion.
fn flex_widths(available: f32, boxes: &[(f32, f32)]) -> Vec<f32> {
    let max_sum: f32 = boxes.iter().map(|&(_, max)| max).sum();
    let min_sum: f32 = boxes.iter().map(|&(min, _)| min).sum();
    let share = |base: Vec<f32>, space: f32, factors: Vec<f32>| -> Vec<f32> {
        let sum: f32 = factors.iter().sum();
        let (factors, sum) = if sum == 0.0 {
            (vec![1.0; base.len()], base.len() as f32)
        } else {
            (factors, sum)
        };
        base.iter()
            .zip(&factors)
            .map(|(base, factor)| (base + space * factor / sum).max(0.0))
            .collect()
    };
    if max_sum < available {
        share(
            boxes.iter().map(|&(_, max)| max).collect(),
            available - max_sum,
            boxes.iter().map(|&(_, max)| max).collect(),
        )
    } else if min_sum < available {
        share(
            boxes.iter().map(|&(min, _)| min).collect(),
            available - min_sum,
            boxes.iter().map(|&(min, max)| max - min).collect(),
        )
    } else {
        share(
            boxes.iter().map(|&(min, _)| min).collect(),
            available - min_sum,
            boxes.iter().map(|&(min, _)| min).collect(),
        )
    }
}

/// The outer widths of the left, centre and right box of a row (0 for a box that is not there).
/// The centre box stays in the middle: it is sized against twice the wider of the others.
fn distribute_row(available: Px, entries: &[Option<RowEntry>]) -> [Px; 3] {
    let available = available.to_px();
    let at = |i: usize| entries.get(i).copied().flatten();
    let (left, centre, right) = (at(0), at(1), at(2));
    let range = |entry: &RowEntry| (entry.min.to_px(), entry.max.to_px());
    let fixed = |entry: &RowEntry| entry.fixed.map(Px::to_px);
    let mut widths = [0.0f32; 3];
    // the box with a width of its own
    for (i, entry) in [left, centre, right].iter().enumerate() {
        if let Some(width) = entry.as_ref().and_then(fixed) {
            widths[i] = width;
        }
    }
    let auto = |entry: &Option<RowEntry>| entry.as_ref().is_some_and(|entry| entry.fixed.is_none());
    match centre {
        None => {
            let sides: Vec<usize> = [0, 2]
                .into_iter()
                .filter(|&i| auto(&[left, None, right][i]))
                .collect();
            let used: f32 = [0, 2]
                .iter()
                .filter(|i| !sides.contains(i))
                .map(|&i| widths[i])
                .sum();
            if sides.len() == 1 {
                widths[sides[0]] = (available - used).max(0.0);
            } else if sides.len() == 2 {
                let flexed =
                    flex_widths(available, &[range(&left.unwrap()), range(&right.unwrap())]);
                widths[0] = flexed[0];
                widths[2] = flexed[1];
            }
        }
        Some(centre) => {
            let side_size = |entry: &Option<RowEntry>, pick: fn(&RowEntry) -> f32| {
                entry.as_ref().map_or(0.0, |entry| {
                    entry.fixed.map_or_else(|| pick(entry), Px::to_px)
                })
            };
            if let Some(width) = fixed(&centre) {
                widths[1] = width;
            } else {
                // B against an imaginary box that is as wide as twice the wider of A and C
                let both = (
                    2.0 * side_size(&left, |e| e.min.to_px())
                        .max(side_size(&right, |e| e.min.to_px())),
                    2.0 * side_size(&left, |e| e.max.to_px())
                        .max(side_size(&right, |e| e.max.to_px())),
                );
                let sides_fixed = !auto(&left) && !auto(&right);
                widths[1] = if sides_fixed {
                    (available - 2.0 * widths[0].max(widths[2])).max(0.0)
                } else {
                    flex_widths(available, &[range(&centre), both])[0]
                };
            }
            let rest = ((available - widths[1]) / 2.0).max(0.0);
            for i in [0, 2] {
                if auto(&[left, None, right][i]) {
                    widths[i] = rest;
                }
            }
        }
    }
    widths.map(Px)
}

/// What the page context of a page does to the `page` counter (CSS Paged Media 3, § 6.1): the
/// `counter-reset`, `counter-increment` and `counter-set` of the `@page` rules that apply to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageCounterOps {
    /// The value that the counter is reset to when the page box is generated (before the
    /// increment).
    pub reset: Option<i32>,
    /// What the counter is incremented by: 1 unless `counter-increment` names `page`.
    pub increment: i32,
    /// The value that the counter is set to after the increment.
    pub set: Option<i32>,
}

impl Default for PageCounterOps {
    fn default() -> Self {
        PageCounterOps {
            reset: None,
            increment: 1,
            set: None,
        }
    }
}

impl PageCounterOps {
    /// The operations of the lists of `counter-reset`, `counter-increment` and `counter-set` that
    /// apply to a page. An entry for a counter other than `page` is not for us.
    pub fn from_lists(
        reset: Option<&CounterList>,
        increment: Option<&CounterList>,
        set: Option<&CounterList>,
    ) -> Self {
        // the values written for `page` in a list (`None` for no value)
        fn entries(list: Option<&CounterList>) -> Vec<Option<i32>> {
            list.map_or_else(Vec::new, |list| {
                list.0
                    .iter()
                    .filter(|(name, _)| name == "page")
                    .map(|(_, value)| *value)
                    .collect()
            })
        }
        let mut ops = PageCounterOps::default();
        // (a counter that is named twice in a `counter-reset` takes the last value; increments add)
        ops.reset = entries(reset).last().map(|value| value.unwrap_or(0));
        let increments = entries(increment);
        if !increments.is_empty() {
            ops.increment = increments.iter().map(|value| value.unwrap_or(1)).sum();
        }
        ops.set = entries(set).last().map(|value| value.unwrap_or(0));
        ops
    }

    /// The value of the counter on a page box, given its value on the page before (0 before the
    /// first page): in the order of CSS Lists 3, reset, then increment, then set.
    pub fn next(&self, before: i64) -> i64 {
        let mut value = self.reset.map_or(before, i64::from);
        value += i64::from(self.increment);
        if let Some(set) = self.set {
            value = i64::from(set);
        }
        value
    }
}

/// The margin boxes of the kinds of pages that the `@page` rules tell apart.
#[derive(Debug, Clone, Default)]
pub struct MarginBoxes {
    pub keys: super::pages::PageKeys,
    pub pages: HashMap<PageContext, Vec<ResolvedMarginBox>>,
    /// What the page context does to the `page` counter, by kind of page.
    pub counters: HashMap<PageContext, PageCounterOps>,
    /// The `-umbruch-page-label` of the kinds of pages.
    pub labels: HashMap<PageContext, PageLabelSpec>,
    /// The counter styles of the document, which the numbers of the margin boxes are written in.
    pub counter_styles: std::sync::Arc<CounterStyles>,
}

impl MarginBoxes {
    /// Whether the document has any headers or footers at all.
    pub fn is_empty(&self) -> bool {
        self.pages.values().all(|boxes| boxes.is_empty())
    }

    /// The operations on the `page` counter of a page.
    fn counter_ops(&self, page: &PageContext) -> PageCounterOps {
        self.counters
            .get(&normalize(page, &self.keys, Scope::Full))
            .copied()
            .unwrap_or_default()
    }

    /// The `-umbruch-page-label` of a page.
    fn label_spec(&self, page: &PageContext) -> &PageLabelSpec {
        self.labels
            .get(&normalize(page, &self.keys, Scope::Full))
            .unwrap_or(&PageLabelSpec::Auto)
    }

    /// The value of the `page` counter on every one of the first `num_pages` pages, which are
    /// the pages of `pages`.
    pub fn page_numbers(&self, pages: &Pages, num_pages: usize, rtl: bool) -> Vec<i64> {
        let mut number = 0;
        (0..num_pages)
            .map(|index| {
                number = self
                    .counter_ops(&page_context(pages, index, rtl))
                    .next(number);
                number
            })
            .collect()
    }

    fn for_page(&self, page: &PageContext) -> &[ResolvedMarginBox] {
        self.pages
            .get(&normalize(page, &self.keys, Scope::Full))
            .map_or(&[], Vec::as_slice)
    }
}

/// The page context of the page with this index.
fn page_context(pages: &Pages, index: usize, rtl: bool) -> PageContext {
    pages.0.get(index).cloned().unwrap_or(PageContext {
        index,
        name: None,
        rtl,
        groups: vec![],
        blank: false,
    })
}

fn content_text(
    content: &[ContentItem],
    page: i64,
    pages: usize,
    styles: &CounterStyles,
    strings: &PageStrings,
    index: usize,
) -> String {
    content
        .iter()
        .map(|item| match item {
            ContentItem::String(string) => string.clone(),
            ContentItem::Counter(CounterName::Page, style) => styles.representation(style, page),
            ContentItem::Counter(CounterName::Pages, style) => {
                styles.representation(style, pages as i64)
            }
            ContentItem::NamedString(name, selector) => strings.value(name, *selector, index),
        })
        .collect()
}

/// The named strings that the elements of the document set with `string-set`, with the page
/// where each of them starts, in the order of the document. A resource, made when the pages are.
#[derive(Debug, Clone, Default)]
pub struct PageStrings(pub Vec<(usize, String, String)>);

impl PageStrings {
    /// The value that `string(name, selector)` has on the page with this index.
    pub fn value(&self, name: &str, selector: StringSelector, page: usize) -> String {
        let named = || self.0.iter().filter(|(_, other, _)| other == name);
        // what the page starts with: the last value that was set before it
        let entry = || {
            named()
                .take_while(|(at, _, _)| *at < page)
                .last()
                .map(|(_, _, value)| value.clone())
                .unwrap_or_default()
        };
        let mut on_page = named().filter(|(at, _, _)| *at == page);
        match selector {
            StringSelector::First | StringSelector::Start => on_page
                .next()
                .map(|(_, _, value)| value.clone())
                .unwrap_or_else(entry),
            StringSelector::Last => on_page
                .last()
                .map(|(_, _, value)| value.clone())
                .unwrap_or_else(entry),
            StringSelector::FirstExcept => {
                if on_page.next().is_some() {
                    String::new()
                } else {
                    entry()
                }
            }
        }
    }
}

/// The values that the elements of the tree set with `string-set`, on the pages where they
/// start. The elements are in the order of the document; an element without a box (`display:
/// none`) sets nothing.
pub fn collect_page_strings(world: &specs::World, dom: &crate::tree::DomRef) -> PageStrings {
    use crate::parser::ParsedData;
    use crate::style::properties::generated::StringPart;
    use crate::tree::{NodeData, TreeLinked};
    use specs::{Join, WorldExt};

    fn text_of(node: &crate::tree::DomRef, out: &mut String) {
        for child in TreeLinked::children(node) {
            match &child.html_data {
                ParsedData::Text(text) => out.push_str(&text.borrow()),
                ParsedData::Element(data) => {
                    if data.pseudo_element().is_some() {
                        continue;
                    }
                    if NodeData::style(&child).is_some_and(|style| {
                        style.box_.display == crate::style::properties::computed::Display::None
                    }) {
                        continue;
                    }
                    text_of(&child, out);
                }
                _ => {}
            }
        }
    }

    /// The page of the first box that the element or else its descendants have.
    fn page_of(
        node: &crate::tree::DomRef,
        positions: &specs::ReadStorage<Position>,
    ) -> Option<usize> {
        if let Some(entity) = node.layout_entity.get() {
            if let Some(position) = positions.get(entity.0) {
                return Some(position.page);
            }
        }
        TreeLinked::children(node)
            .into_iter()
            .find_map(|child| page_of(&child, positions))
    }

    fn walk(
        node: &crate::tree::DomRef,
        positions: &specs::ReadStorage<Position>,
        out: &mut Vec<(usize, String, String)>,
    ) {
        if let ParsedData::Element(data) = &node.html_data {
            if let Some(style) =
                NodeData::style(node).filter(|style| !style.generated.string_set.0.is_empty())
            {
                if style.box_.display != crate::style::properties::computed::Display::None {
                    if let Some(page) = page_of(node, positions) {
                        let mut text = String::new();
                        text_of(node, &mut text);
                        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        for (name, parts) in &style.generated.string_set.0 {
                            let value: String = parts
                                .iter()
                                .map(|part| match part {
                                    StringPart::String(string) => string.clone(),
                                    StringPart::Text => text.clone(),
                                    StringPart::FirstLetter => {
                                        text.chars().next().map(String::from).unwrap_or_default()
                                    }
                                    StringPart::Generated => String::new(),
                                    StringPart::Attr(name) => {
                                        crate::tagging::attribute(data, name).unwrap_or_default()
                                    }
                                })
                                .collect();
                            out.push((page, name.clone(), value));
                        }
                    }
                }
            }
        }
        for child in TreeLinked::children(node) {
            walk(&child, positions, out);
        }
    }

    let positions = world.read_storage::<Position>();
    let mut out = vec![];
    walk(dom, &positions, &mut out);
    let _ = (&positions).join();
    PageStrings(out)
}

/// How the number of a page is written in its label in the PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelStyle {
    Decimal,
    LowerRoman,
    UpperRoman,
    LowerLetters,
    UpperLetters,
}

impl LabelStyle {
    fn counter_style(self) -> CounterStyleRef {
        CounterStyleRef::named(match self {
            LabelStyle::Decimal => "decimal",
            LabelStyle::LowerRoman => "lower-roman",
            LabelStyle::UpperRoman => "upper-roman",
            LabelStyle::LowerLetters => "lower-alpha",
            LabelStyle::UpperLetters => "upper-alpha",
        })
    }
}

/// A range of pages with the same kind of label: from `first_page` (counted from 0) to the page
/// before the start of the next range. The pages of the range are numbered from `start` in the
/// style, after the prefix; without a style the label is the prefix alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageLabelRange {
    pub first_page: usize,
    pub style: Option<LabelStyle>,
    pub prefix: String,
    pub start: u32,
}

/// The ranges of the labels of the pages, a resource of the world of the document.
#[derive(Debug, Clone, Default)]
pub struct PageLabels(pub Vec<PageLabelRange>);

/// The style that the PDF has for a counter style: the predefined roman and alphabetic ones (not
/// when a `@counter-style` rule defines the name). The other styles (leading zeros, scripts,
/// symbols, styles of the author) are numbers in decimal.
fn label_style(style: &CounterStyleRef, styles: &CounterStyles) -> LabelStyle {
    let CounterStyleRef::Name(name) = style else {
        return LabelStyle::Decimal;
    };
    if styles.is_author_defined(name) {
        return LabelStyle::Decimal;
    }
    match name.to_ascii_lowercase().as_str() {
        "lower-roman" => LabelStyle::LowerRoman,
        "upper-roman" => LabelStyle::UpperRoman,
        "lower-alpha" | "lower-latin" => LabelStyle::LowerLetters,
        "upper-alpha" | "upper-latin" => LabelStyle::UpperLetters,
        _ => LabelStyle::Decimal,
    }
}

/// The style of the number and the prefix of a label written like `content`: the literal text
/// before `counter(page, <style>)` is the prefix. `None` if there is no `counter(page)` that only
/// strings come before; what comes after the number is not part of the label.
fn label_of(content: &[ContentItem], styles: &CounterStyles) -> Option<(LabelStyle, String)> {
    let mut prefix = String::new();
    for item in content {
        match item {
            ContentItem::String(string) => prefix.push_str(string),
            ContentItem::Counter(CounterName::Pages, _) | ContentItem::NamedString(..) => {
                return None;
            }
            ContentItem::Counter(CounterName::Page, style) => {
                return Some((label_style(style, styles), prefix));
            }
        }
    }
    None
}

/// The style of the number of a page for `-umbruch-page-label: auto`: if the margin boxes of the
/// page (headers and footers) have exactly one `counter(page)` between them, its style. With none
/// or with several (which could differ) there is nothing to follow. The text around the counter
/// is not a prefix of the label: it could be anything, like the title of the book.
fn sole_counter_style(boxes: &[ResolvedMarginBox], styles: &CounterStyles) -> Option<LabelStyle> {
    let mut styles = boxes
        .iter()
        .flat_map(|margin_box| &margin_box.content)
        .filter_map(|item| match item {
            ContentItem::Counter(CounterName::Page, style) => Some(label_style(style, styles)),
            _ => None,
        });
    let style = styles.next()?;
    styles.next().is_none().then_some(style)
}

/// The ranges of the labels of the pages. The label of a page is decided by its
/// `-umbruch-page-label` (`auto`: the style of the one `counter(page)` of its margin boxes) and
/// the value of its `page` counter. A page that has no label from that has its number in decimal. Empty if all labels are the numbers of the pages in decimal, which
/// the PDF needs no `/PageLabels` for.
///
/// Must run after the margin boxes are known, like [`MarginBoxPaint`].
pub fn page_label_ranges(world: &specs::World) -> Vec<PageLabelRange> {
    use specs::{Join, WorldExt};

    let margin_boxes = world.read_resource::<MarginBoxes>();
    if margin_boxes.is_empty() && margin_boxes.counters.is_empty() && margin_boxes.labels.is_empty()
    {
        return vec![];
    }
    let pages = world.read_resource::<Pages>();
    let page_margins = world.read_resource::<PageMargins>();
    let positions = world.read_storage::<Position>();
    let num_pages = (&positions)
        .join()
        .map(|pos| pos.page + 1)
        .max()
        .unwrap_or(0);
    let numbers = margin_boxes.page_numbers(&pages, num_pages, page_margins.rtl);

    let mut ranges: Vec<PageLabelRange> = Vec::new();
    for (page, &number) in numbers.iter().enumerate() {
        let context = page_context(&pages, page, page_margins.rtl);
        let (style, prefix) = match margin_boxes.label_spec(&context) {
            PageLabelSpec::None => None,
            PageLabelSpec::Content(content) => label_of(content, &margin_boxes.counter_styles),
            PageLabelSpec::Auto => sole_counter_style(
                margin_boxes.for_page(&context),
                &margin_boxes.counter_styles,
            )
            .map(|style| (style, String::new())),
        }
        .unwrap_or((LabelStyle::Decimal, String::new()));
        // a label of the PDF has a positive number: the others are written out
        let (style, prefix, start) = if number >= 1 {
            (Some(style), prefix, number.min(i64::from(u32::MAX)) as u32)
        } else {
            (
                None,
                prefix
                    + &margin_boxes
                        .counter_styles
                        .representation(&style.counter_style(), number),
                1,
            )
        };
        // the labels of the pages go on counting, in the same style, as long as the counter does
        let continues = ranges.last().is_some_and(|last| {
            last.style == style
                && style.is_some()
                && last.prefix == prefix
                && numbers[page - 1] + 1 == number
        });
        if !continues {
            ranges.push(PageLabelRange {
                first_page: page,
                style,
                prefix,
                start,
            });
        }
    }
    if let [only] = ranges.as_slice() {
        if only.style == Some(LabelStyle::Decimal) && only.prefix.is_empty() && only.start == 1 {
            return vec![];
        }
    }
    ranges
}

/// The value of the `page` counter on every page of the laid out document.
pub fn page_counter_values(world: &specs::World) -> Vec<i64> {
    use specs::{Join, WorldExt};

    let margin_boxes = world.read_resource::<MarginBoxes>();
    let pages = world.read_resource::<Pages>();
    let page_margins = world.read_resource::<PageMargins>();
    let positions = world.read_storage::<Position>();
    let num_pages = (&positions)
        .join()
        .map(|pos| pos.page + 1)
        .max()
        .unwrap_or(0);
    margin_boxes.page_numbers(&pages, num_pages, page_margins.rtl)
}

/// Creates the text and decorations of the margin boxes of every page.
pub struct MarginBoxPaint;

impl<'a> System<'a> for MarginBoxPaint {
    type SystemData = (
        Entities<'a>,
        Read<'a, MarginBoxes>,
        Read<'a, PageStrings>,
        Read<'a, FontMap>,
        Read<'a, Pages>,
        Read<'a, PageMargins>,
        ReadExpect<'a, PageGeometry>,
        WriteStorage<'a, Position>,
        WriteStorage<'a, Paragraph>,
        WriteStorage<'a, Decoration>,
        WriteStorage<'a, ComputedValues>,
        WriteStorage<'a, VectorGraphics>,
        specs::Write<'a, PaintMarginBoxes>,
    );

    fn run(
        &mut self,
        (
            entities,
            margin_boxes,
            strings,
            font_map,
            pages,
            page_margins,
            geometry,
            mut positions,
            mut paragraphs,
            mut decorations,
            mut styles,
            mut graphics,
            mut paint_margins,
        ): Self::SystemData,
    ) {
        use specs::Join;

        if margin_boxes.is_empty() {
            return;
        }
        let num_pages = (&positions)
            .join()
            .map(|pos| pos.page + 1)
            .max()
            .unwrap_or(0);

        let numbers = margin_boxes.page_numbers(&pages, num_pages, page_margins.rtl);
        for page in 0..num_pages {
            let context = page_context(&pages, page, page_margins.rtl);
            // the margins of the page: the inner and outer margins of a book differ, and the
            // first page of a document can have other margins
            let edges = page_margins.edges(&context);
            let (margin_left, margin_right) = (edges.left, edges.right);
            let (page_width, page_height) =
                page_margins.size(&context, (geometry.width, geometry.height));
            let boxes = margin_boxes.for_page(&context);
            let rtl = page_margins.rtl;
            // the text of every box: the widths of the boxes of a row depend on all of them
            let texts: Vec<String> = boxes
                .iter()
                .map(|margin_box| {
                    let mut text = content_text(
                        &margin_box.content,
                        numbers[page],
                        num_pages,
                        &margin_boxes.counter_styles,
                        &strings,
                        page,
                    );
                    if let Some(transformed) = crate::layout::text::transform::apply(
                        &text,
                        margin_box.text_transform,
                        &margin_box.lang,
                        &mut false,
                    ) {
                        text = transformed;
                    }
                    text
                })
                .collect();
            let available = page_width - margin_left - margin_right;
            // the left, centre and right boxes of the top and of the bottom share the width
            let mut spans: Vec<Option<(Px, Px)>> = vec![None; boxes.len()];
            {
                use MarginBoxKind::*;
                for row in [
                    [TopLeft, TopCenter, TopRight],
                    [BottomLeft, BottomCenter, BottomRight],
                ] {
                    let index: Vec<Option<usize>> = row
                        .iter()
                        .map(|&kind| boxes.iter().position(|margin_box| margin_box.kind == kind))
                        .collect();
                    let entries: Vec<Option<RowEntry>> = index
                        .iter()
                        .map(|&at| {
                            at.map(|at| {
                                let margin_box = &boxes[at];
                                let font = &font_map[&margin_box.face.font_name];
                                let extras = margin_box.horizontal_extras(available);
                                let (max, min) =
                                    text_widths(&texts[at], font, &margin_box.face, rtl);
                                RowEntry {
                                    fixed: margin_box
                                        .fixed_width(available)
                                        .map(|width| width + extras),
                                    max: max + extras,
                                    min: min + extras,
                                }
                            })
                        })
                        .collect();
                    let widths = distribute_row(available, &entries);
                    let [left, centre, right] = [0, 1, 2].map(|i| widths[i]);
                    let places = [Px(0.0), (available - centre) / 2.0, available - right];
                    let _ = left;
                    for i in 0..3 {
                        // (a box with a width of its own is placed in the whole row, which its
                        // percentages refer to)
                        if let Some(at) =
                            index[i].filter(|&at| boxes[at].fixed_width(available).is_none())
                        {
                            spans[at] = Some((margin_left + places[i], widths[i]));
                        }
                    }
                }
            }
            for (at, margin_box) in boxes.iter().enumerate() {
                use MarginBoxKind::*;
                let (x, width) = match margin_box.kind {
                    TopLeftCorner | BottomLeftCorner => (Px(0.0), margin_left),
                    TopRightCorner | BottomRightCorner => (page_width - margin_right, margin_right),
                    _ => spans[at].unwrap_or((margin_left, available)),
                };
                let (y, height) = if margin_box.is_header() {
                    (Px(0.0), edges.top)
                } else {
                    (page_height - edges.bottom, edges.bottom)
                };
                // Place these after the page body, including in the text extraction order.
                let area = Position {
                    x,
                    y,
                    width,
                    height,
                    page,
                    z: ZIndex(i64::MAX),
                };
                let (content, decoration) = margin_box.layout(area);
                let mut paint = PaintMarginBox {
                    page,
                    decoration: None,
                    paragraph: None,
                    text_decoration: None,
                };
                let border = decoration.border;
                if decoration.background_color.alpha() > 0
                    || decoration.has_background_image
                    || [border.top, border.bottom, border.left, border.right]
                        .iter()
                        .any(|&width| width > Px::ZERO)
                {
                    paint.decoration = Some(
                        entities
                            .build_entity()
                            .with(content, &mut positions)
                            .with(decoration, &mut decorations)
                            .with(margin_box.style.clone(), &mut styles)
                            .build(),
                    );
                }
                let text = &texts[at];
                if text.is_empty() {
                    if paint.decoration.is_some() {
                        paint_margins.0.push(paint);
                    }
                    continue;
                }
                let face = &margin_box.face;
                let font = &font_map[&face.font_name];
                let ascent = font.scale_to_px(font.ascent(), face.font_size);
                let descent = font.scale_to_px(font.descent(), face.font_size).abs();
                let line_height = ascent + descent;
                // the text is broken into lines at the spaces if it is wider than the box
                let lines = wrap_text(text, content.width, |word| {
                    shape_line(word, font, face, rtl).width
                });
                let shaped: Vec<ShapedLine> = lines
                    .iter()
                    .map(|line| shape_line(line, font, face, rtl))
                    .collect();
                let widest = shaped
                    .iter()
                    .map(|line| line.width)
                    .fold(Px::ZERO, |a, b| if b > a { b } else { a });
                let height = line_height * shaped.len() as f32;
                let block = margin_box.text_position(content, widest, height, rtl);
                // where each line starts: aligned in the width of the box
                let line_x = |width: Px| {
                    let aligned = match margin_box.text_align.resolve(rtl) {
                        TextAlign::Center => (content.width - width) / 2.0,
                        TextAlign::Right => content.width - width,
                        _ => Px(0.0),
                    };
                    content.x + aligned
                };
                let decoration = margin_box.style.appearance.text_decoration;
                let decoration_style = super::components::DecorationStyle::of(&margin_box.style);
                // every line is a paragraph of its own: the first goes with the decoration of the box
                for (number, mut line) in shaped.into_iter().enumerate() {
                    let x = line_x(line.width);
                    let top = block.y + line_height * number as f32;
                    let baseline = top + ascent;
                    line.ops.insert(0, TextOperator::BeginArtifact);
                    line.ops.push(TextOperator::EndMarkedContent);
                    let position = Position {
                        x,
                        y: top,
                        width: line.width,
                        height: line_height,
                        ..content
                    };
                    let mut line_paint = if number == 0 {
                        std::mem::replace(
                            &mut paint,
                            PaintMarginBox {
                                page,
                                decoration: None,
                                paragraph: None,
                                text_decoration: None,
                            },
                        )
                    } else {
                        PaintMarginBox {
                            page,
                            decoration: None,
                            paragraph: None,
                            text_decoration: None,
                        }
                    };
                    line_paint.paragraph = Some(
                        entities
                            .build_entity()
                            .with(position, &mut positions)
                            .with(
                                Paragraph {
                                    start_pos: (x, baseline),
                                    ops: line.ops,
                                    color_glyphs: line
                                        .color_glyphs
                                        .into_iter()
                                        .map(|glyph| PlacedColorGlyph {
                                            x: glyph.x + x,
                                            baseline: glyph.baseline + baseline,
                                            ..glyph
                                        })
                                        .collect(),
                                },
                                &mut paragraphs,
                            )
                            .build(),
                    );
                    if !decoration.is_none() && line.width > Px::ZERO {
                        let ops = decoration_lines(face.font_size, decoration, &decoration_style)
                            .into_iter()
                            .filter(|&(_, enabled)| enabled)
                            .map(|((offset, thickness), _)| {
                                let y = baseline + offset;
                                GraphicsOp::Line {
                                    from_x: x,
                                    from_y: y,
                                    to_x: x + line.width,
                                    to_y: y,
                                    thickness,
                                }
                            })
                            .collect();
                        line_paint.text_decoration = Some(
                            entities
                                .build_entity()
                                .with(position, &mut positions)
                                .with(
                                    VectorGraphics {
                                        ops,
                                        color: Some(
                                            decoration_style.color.clone().unwrap_or(face.color),
                                        ),
                                    },
                                    &mut graphics,
                                )
                                .build(),
                        );
                    }
                    paint_margins.0.push(line_paint);
                }
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn a_string_has_the_value_that_the_page_sets_or_starts_with() {
        let strings = PageStrings(vec![
            (0, "chapter".into(), "One".into()),
            (2, "chapter".into(), "Two".into()),
            (2, "chapter".into(), "Three".into()),
            (0, "other".into(), "x".into()),
        ]);
        let value = |name, selector, page| strings.value(name, selector, page);
        use StringSelector::*;
        assert_eq!(value("chapter", First, 0), "One");
        // page 1 sets nothing: it starts with the last value of the page before
        assert_eq!(value("chapter", First, 1), "One");
        assert_eq!(value("chapter", Last, 1), "One");
        assert_eq!(value("chapter", FirstExcept, 1), "One");
        assert_eq!(value("chapter", First, 2), "Two");
        assert_eq!(value("chapter", Last, 2), "Three");
        assert_eq!(value("chapter", FirstExcept, 2), "");
        assert_eq!(value("chapter", First, 3), "Three");
        assert_eq!(value("missing", First, 3), "");
    }

    fn entry(min: f32, max: f32) -> Option<RowEntry> {
        Some(RowEntry {
            fixed: None,
            min: Px(min),
            max: Px(max),
        })
    }

    fn row(available: f32, entries: [Option<RowEntry>; 3]) -> [f32; 3] {
        distribute_row(Px(available), &entries).map(Px::to_px)
    }

    #[test]
    fn a_lone_centre_box_takes_the_row_and_stays_centred() {
        assert_eq!(
            row(400.0, [None, entry(20.0, 100.0), None]),
            [0.0, 400.0, 0.0]
        );
    }

    #[test]
    fn a_centre_box_keeps_the_middle_with_boxes_on_both_sides() {
        // 100 + 2 * 80 fits: the sides get what is left of the row, half each
        let [left, centre, right] = row(
            400.0,
            [entry(10.0, 80.0), entry(20.0, 100.0), entry(10.0, 60.0)],
        );
        assert_eq!(left, right);
        assert!((left + centre + right - 400.0).abs() < 0.01);
        assert!(centre >= 100.0);
        // the left box that has no partner on the right still leaves the middle in the middle
        let [left, centre, right] = row(400.0, [entry(10.0, 80.0), entry(20.0, 100.0), None]);
        assert_eq!(right, 0.0);
        assert!((left * 2.0 + centre - 400.0).abs() < 0.01);
    }

    #[test]
    fn long_texts_share_the_row_without_overlapping() {
        // the centre text (430) and a left text (80) do not fit next to each other in 480
        let [left, centre, right] = row(480.0, [entry(40.0, 80.0), entry(60.0, 430.0), None]);
        assert!(left * 2.0 + centre <= 480.1, "{left} {centre} {right}");
        assert_eq!(right, 0.0);
        assert!(centre < 430.0);
        assert!(left >= 40.0);
    }

    #[test]
    fn two_boxes_without_a_centre_share_in_proportion() {
        let [left, centre, right] = row(300.0, [entry(10.0, 100.0), None, entry(10.0, 200.0)]);
        assert_eq!(centre, 0.0);
        assert!((left - 100.0).abs() < 0.01 && (right - 200.0).abs() < 0.01);
        let [left, _, right] = row(600.0, [entry(10.0, 100.0), None, entry(10.0, 200.0)]);
        assert!((left - 200.0).abs() < 0.01 && (right - 400.0).abs() < 0.01);
    }

    #[test]
    fn a_fixed_width_stays_and_the_other_box_takes_the_rest() {
        let fixed = Some(RowEntry {
            fixed: Some(Px(100.0)),
            min: Px(100.0),
            max: Px(100.0),
        });
        let [left, _, right] = row(400.0, [fixed, None, entry(10.0, 20.0)]);
        assert_eq!((left, right), (100.0, 300.0));
    }

    #[test]
    fn text_is_wrapped_at_the_spaces() {
        let measure = |text: &str| Px(text.chars().count() as f32);
        assert_eq!(wrap_text("aa bb cc", Px(5.0), measure), vec!["aa bb", "cc"]);
        assert_eq!(
            wrap_text("aaaaaaaa b", Px(3.0), measure),
            vec!["aaaaaaaa", "b"]
        );
        assert_eq!(wrap_text("short", Px(50.0), measure), vec!["short"]);
        assert_eq!(wrap_text("", Px(5.0), measure), vec![""]);
    }

    use crate::style::parse::{PagePseudo, PageSelector, Styles};

    fn style(name: &str) -> CounterStyleRef {
        CounterStyleRef::named(name)
    }

    fn styles() -> CounterStyles {
        CounterStyles::default()
    }

    fn margin_box(kind: MarginBoxKind, content: Vec<ContentItem>) -> ResolvedMarginBox {
        ResolvedMarginBox {
            kind,
            content,
            face: Default::default(),
            text_transform: Default::default(),
            lang: Default::default(),
            text_align: TextAlign::Center,
            style: Default::default(),
        }
    }

    #[test]
    fn auto_follows_the_one_counter_of_the_margin_boxes() {
        let number = |style| ContentItem::Counter(CounterName::Page, style);
        let pages = |style| ContentItem::Counter(CounterName::Pages, style);
        let text = |text: &str| ContentItem::String(text.into());
        // no number
        assert_eq!(sole_counter_style(&[], &styles()), None);
        assert_eq!(
            sole_counter_style(
                &[margin_box(MarginBoxKind::TopLeft, vec![text("Title")])],
                &styles()
            ),
            None
        );
        // one counter, wherever it is, and whatever is around it: the text is no prefix
        let one = |kind, content| sole_counter_style(&[margin_box(kind, content)], &styles());
        assert_eq!(
            one(
                MarginBoxKind::BottomCenter,
                vec![text("A-"), number(style("upper-roman")), text(" of ")]
            ),
            Some(LabelStyle::UpperRoman)
        );
        assert_eq!(
            one(
                MarginBoxKind::TopLeft,
                vec![text("My Book - "), number(style("lower-alpha"))]
            ),
            Some(LabelStyle::LowerLetters)
        );
        // the total of pages is another counter
        assert_eq!(
            one(
                MarginBoxKind::BottomRight,
                vec![
                    number(style("lower-roman")),
                    text("/"),
                    pages(style("decimal"))
                ]
            ),
            Some(LabelStyle::LowerRoman)
        );
        // styles that the PDF has no label for are decimal
        assert_eq!(
            one(
                MarginBoxKind::BottomCenter,
                vec![number(style("decimal-leading-zero"))]
            ),
            Some(LabelStyle::Decimal)
        );
        // several counters, in one box or in several: nothing to follow
        assert_eq!(
            one(
                MarginBoxKind::BottomCenter,
                vec![number(style("lower-roman")), number(style("decimal"))]
            ),
            None
        );
        let boxes = [
            margin_box(MarginBoxKind::TopCenter, vec![number(style("lower-alpha"))]),
            margin_box(
                MarginBoxKind::BottomRight,
                vec![number(style("lower-roman"))],
            ),
        ];
        assert_eq!(sole_counter_style(&boxes, &styles()), None);
    }

    #[test]
    fn the_label_property_has_a_prefix() {
        let content = [
            ContentItem::String("A-".into()),
            ContentItem::Counter(CounterName::Page, style("upper-roman")),
            ContentItem::String(" of".into()),
        ];
        assert_eq!(
            label_of(&content, &styles()),
            Some((LabelStyle::UpperRoman, "A-".to_string()))
        );
        assert_eq!(
            label_of(&[ContentItem::String("x".into())], &styles()),
            None
        );
        assert_eq!(
            label_of(
                &[
                    ContentItem::Counter(CounterName::Pages, style("decimal")),
                    content[1].clone()
                ],
                &styles()
            ),
            None
        );
    }

    fn list(entries: &[(&str, Option<i32>)]) -> CounterList {
        CounterList(
            entries
                .iter()
                .map(|(name, value)| (name.to_string(), *value))
                .collect(),
        )
    }

    #[test]
    fn the_page_counter_follows_the_page_context() {
        let numbers = |ops: &[PageCounterOps]| {
            let mut value = 0;
            ops.iter()
                .map(|ops| {
                    value = ops.next(value);
                    value
                })
                .collect::<Vec<_>>()
        };
        let plain = PageCounterOps::default();
        assert_eq!(numbers(&[plain; 4]), [1, 2, 3, 4]);
        // CSS Paged Media 3, 6.1: `counter-increment: page 2` makes all pages even-numbered
        let twice = PageCounterOps::from_lists(None, Some(&list(&[("page", Some(2))])), None);
        assert_eq!(numbers(&[twice; 3]), [2, 4, 6]);
        // the reset comes before the increment (CSS Lists 3): `page 0` makes this page the first
        let restart = PageCounterOps::from_lists(Some(&list(&[("page", Some(0))])), None, None);
        assert_eq!(numbers(&[plain, plain, restart, plain]), [1, 2, 1, 2]);
        // no number: 0
        let restart = PageCounterOps::from_lists(Some(&list(&[("page", None)])), None, None);
        assert_eq!(numbers(&[plain, plain, restart]), [1, 2, 1]);
        // `counter-set` comes after the increment
        let set = PageCounterOps::from_lists(None, None, Some(&list(&[("page", Some(10))])));
        assert_eq!(numbers(&[plain, set, plain]), [1, 10, 11]);
        // other counters are not for us, and an increment without a value is 1
        let other = PageCounterOps::from_lists(
            Some(&list(&[("chapter", Some(5))])),
            Some(&list(&[
                ("chapter", Some(7)),
                ("page", None),
                ("page", Some(2)),
            ])),
            None,
        );
        assert_eq!(
            other,
            PageCounterOps {
                reset: None,
                increment: 3,
                set: None
            }
        );
    }

    #[test]
    fn page_labels_are_parsed() {
        use crate::style::parse::{PageLabelSpec, Styles};

        let label = |css: &str| {
            let mut styles = Styles::default();
            styles.parse_css(&format!("@page {{ -umbruch-page-label: {css} }}"));
            styles.rules_iter().last().unwrap().page_label.clone()
        };
        assert_eq!(label("auto"), Some(PageLabelSpec::Auto));
        assert_eq!(label("none"), Some(PageLabelSpec::None));
        assert_eq!(
            label("\"A-\" counter(page, upper-roman)"),
            Some(PageLabelSpec::Content(vec![
                ContentItem::String("A-".into()),
                ContentItem::Counter(CounterName::Page, style("upper-roman")),
            ]))
        );
        // no number, the total of pages, or something else before the number
        for invalid in [
            "\"x\"",
            "counter(pages)",
            "counter(pages) counter(page)",
            "counter(page) counter(page)",
            "red",
        ] {
            let valid = label(invalid).is_some();
            assert_eq!(valid, invalid == "counter(page) counter(page)", "{invalid}");
        }
    }

    #[test]
    fn counters_are_formatted() {
        let content = [
            ContentItem::String("Page ".into()),
            ContentItem::Counter(CounterName::Page, style("decimal")),
            ContentItem::String(" of ".into()),
            ContentItem::Counter(CounterName::Pages, style("lower-roman")),
        ];
        assert_eq!(
            content_text(&content, 2, 14, &styles(), &PageStrings::default(), 0),
            "Page 2 of xiv"
        );
    }

    #[test]
    fn counters_are_formatted_in_every_style() {
        let format = |style, value| {
            content_text(
                &[ContentItem::Counter(CounterName::Page, style)],
                value,
                1,
                &styles(),
                &PageStrings::default(),
                0,
            )
        };

        assert_eq!(format(style("decimal"), 1), "1");
        assert_eq!(format(style("decimal-leading-zero"), 1), "01");
        assert_eq!(format(style("decimal-leading-zero"), 27), "27");
        assert_eq!(format(style("lower-roman"), 4), "iv");
        assert_eq!(format(style("upper-roman"), 4), "IV");
        assert_eq!(format(style("lower-alpha"), 1), "a");
        assert_eq!(format(style("upper-alpha"), 1), "A");
        // past z the alphabetic styles continue with aa, ab, …
        assert_eq!(format(style("lower-alpha"), 26), "z");
        assert_eq!(format(style("lower-alpha"), 27), "aa");
        // roman numerals and letters start at 1, so 0 falls back to decimal
        assert_eq!(format(style("lower-roman"), 0), "0");
        assert_eq!(format(style("lower-alpha"), 0), "0");
        assert_eq!(format(style("arabic-indic"), 1405), "١٤٠٥");
        assert_eq!(format(style("persian"), 90), "۹۰");
    }

    #[test]
    fn unknown_counter_styles_are_decimal_when_written() {
        let mut styles = Styles::default();
        styles.parse_css(
            "@page { @bottom-center { content: counter(page, cjk-ideographic) \" / \" counter(pages) } }",
        );
        let rule = styles.rules_iter().last().unwrap();
        assert_eq!(
            rule.margin_boxes[0].content,
            Some(vec![
                ContentItem::Counter(CounterName::Page, style("cjk-ideographic")),
                ContentItem::String(" / ".into()),
                ContentItem::Counter(CounterName::Pages, style("decimal")),
            ])
        );
        // (a name that no style has is decimal when the number is written)
        assert_eq!(
            content_text(
                rule.margin_boxes[0].content.as_ref().unwrap(),
                7,
                9,
                &CounterStyles::default(),
                &PageStrings::default(),
                0
            ),
            "7 / 9"
        );
    }

    #[test]
    fn string_names_a_string_of_the_page() {
        let mut styles = Styles::default();
        styles
            .parse_css("@page { @top-center { content: string(chapter) \" \" string(c, last) } }");
        let rule = styles.rules_iter().last().unwrap();
        assert_eq!(
            rule.margin_boxes[0].content,
            Some(vec![
                ContentItem::NamedString("chapter".into(), StringSelector::First),
                ContentItem::String(" ".into()),
                ContentItem::NamedString("c".into(), StringSelector::Last),
            ])
        );
    }

    #[test]
    fn unsupported_content_functions_keep_the_rest_of_the_footer() {
        let mut styles = Styles::default();
        styles.parse_css(
            "@page { @bottom-center { content: \"p. \" counter(page) element(chapter) attr(class) } }",
        );
        let rule = styles.rules_iter().last().unwrap();
        assert_eq!(
            rule.margin_boxes[0].content,
            Some(vec![
                ContentItem::String("p. ".into()),
                ContentItem::Counter(CounterName::Page, style("decimal")),
            ])
        );
    }

    #[test]
    fn margin_boxes_are_parsed() {
        let mut styles = Styles::default();
        styles.parse_css(
            "@page :first { @top-left { content: \"Hi\" counter(page, upper-roman); color: red } @bogus { } }",
        );
        let rule = styles.rules_iter().last().unwrap();
        assert_eq!(
            rule.page_selector(),
            Some(&PageSelector::pseudo(PagePseudo::First))
        );
        assert_eq!(rule.margin_boxes.len(), 1);
        let margin_box = &rule.margin_boxes[0];
        assert_eq!(margin_box.kind, MarginBoxKind::TopLeft);
        assert_eq!(
            margin_box.content,
            Some(vec![
                ContentItem::String("Hi".into()),
                ContentItem::Counter(CounterName::Page, style("upper-roman")),
            ])
        );
    }
}
