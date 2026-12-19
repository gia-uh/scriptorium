//! Puts what the targets of `target-counter()` and the like are into a laid-out document, instead
//! of laying it out again (see [`layout_resolved`](super::layout_resolved)).
//!
//! The first layout of a document does not know the page numbers of the targets, and puts a
//! placeholder where they go (`References::placeholder`). Once the pages are made, the targets
//! are known. Mostly, the numbers take as much room as their placeholders did: a line of a table
//! of contents ends with its number, and its leader takes what the number does not. Then the
//! text of the references is patched: the paragraphs that have them get new break points, and if
//! every one of them has the lines that it had, with the same heights, nothing else of the pages
//! changes, and with it nothing that the references read. Only the line boxes of the
//! paragraphs are put where their new extent puts them, before the lines are made from them.

use std::collections::{HashMap, HashSet};

use specs::{Entity, Join, RunNow, World, WorldExt};

use super::FontMap;
use super::components::{IntrinsicSize, Position, TextRun, VerticalAlignment};
use super::fragments::FragmentTree;
use super::inline::{BreakPointStore, FindPossibleLineBreaks, InlineFormattingContext, Written};
use super::references::{ReferenceRuns, References};
use crate::style::properties::computed::{PixelLength as Px, TextAlign};

/// What [`patch`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Patched {
    /// The texts of the references are those of the targets: the world is laid out for them.
    Done,
    /// The texts cannot be patched, and the world is as it was: it is laid out for the targets
    /// that it was laid out for.
    Unpatchable,
    /// The texts were patched, but a paragraph has other lines now: the world is of no use, and
    /// the document is laid out again.
    Broken,
}

/// What a paragraph that is patched was before.
struct Before {
    paragraph: Entity,
    line_width: f32,
    indent: f32,
    max_content: Px,
    base_rtl: bool,
    /// The extent of every line, and whether it has a leader.
    extents: Vec<(Px, bool)>,
}

/// Patches the texts of the references `runs` of the laid-out `world` for the targets
/// `references` (see the module).
pub(super) fn patch(world: &mut World, runs: &ReferenceRuns, references: &References) -> Patched {
    if !runs.patchable {
        return Patched::Unpatchable;
    }
    // the runs whose text changes, with their new texts
    let changes: Vec<(usize, String)> = {
        let text_runs = world.read_storage::<TextRun>();
        runs.runs
            .iter()
            .enumerate()
            .filter_map(|(index, run)| {
                let text = run.text_for(references);
                let current = &text_runs.get(run.run)?.text;
                (*current != text).then_some((index, text))
            })
            .collect()
    };
    if changes.is_empty() {
        return Patched::Done;
    }
    let Some(befores) = check(world, runs, &changes) else {
        return Patched::Unpatchable;
    };

    // the new texts, in the text runs and in the DOM
    {
        let mut text_runs = world.write_storage::<TextRun>();
        for (index, text) in &changes {
            let run = &runs.runs[*index];
            if let Some(text_run) = text_runs.get_mut(run.run) {
                text_run.text.clone_from(text);
            }
            if let crate::parser::ParsedData::Text(cell) = &run.node.html_data {
                cell.borrow_mut().clone_from(text);
            }
        }
    }
    let mut paragraphs: Vec<Entity> = befores.iter().map(|before| before.paragraph).collect();
    paragraphs.sort();
    FindPossibleLineBreaks {
        only: Some(paragraphs),
    }
    .run_now(world);

    if relines(world, &befores) {
        Patched::Done
    } else {
        Patched::Broken
    }
}

/// Whether the texts of `changes` can be patched without laying anything else out again, as far
/// as can be told before they are: what their paragraphs were, if they can.
fn check(world: &World, runs: &ReferenceRuns, changes: &[(usize, String)]) -> Option<Vec<Before>> {
    use crate::layout::text::whitespace;
    let text_runs = world.read_storage::<TextRun>();
    let font_map = world.read_resource::<FontMap>();
    let word = |ch: Option<char>| ch.is_some_and(char::is_alphanumeric);
    for (index, text) in changes {
        let run = &runs.runs[*index];
        let old = &text_runs.get(run.run)?.text;
        // the text is what the construction would make of it: its white space stays, and the
        // text that follows it follows the same (for its white space and `capitalize`)
        let mut processed = text.clone();
        whitespace::process(&mut processed, run.white_space, run.after_white_space);
        if text.is_empty()
            || processed != *text
            || text.contains('\u{00ad}')
            || old.ends_with([' ', '\n']) != text.ends_with([' ', '\n'])
            || word(old.chars().next_back()) != word(text.chars().next_back())
        {
            return None;
        }
        // (the fallback fonts of the run are those of its old text)
        let font = font_map.get(&text_runs.get(run.run)?.face.font_name)?;
        if !text.chars().all(|ch| font.covers(ch) || old.contains(ch)) {
            return None;
        }
    }

    // the paragraphs of the runs
    let changed: HashSet<Entity> = changes
        .iter()
        .map(|(index, _)| runs.runs[*index].run)
        .collect();
    let entities = world.entities();
    let contexts = world.read_storage::<InlineFormattingContext>();
    let store = world.read_resource::<BreakPointStore>();
    let mut paragraphs: HashMap<Entity, &InlineFormattingContext> = HashMap::new();
    let mut found = 0;
    for (entity, context) in (&entities, &contexts).join() {
        let runs = context
            .elements
            .iter()
            .filter(|element| changed.contains(element))
            .count();
        if runs > 0 {
            found += runs;
            paragraphs.insert(entity, context);
        }
    }
    if found != changed.len() {
        return None;
    }
    paragraphs
        .into_iter()
        .map(|(paragraph, context)| {
            // a paragraph that the pages broke as a whole, whose width does not depend on its
            // content, which has no `inline-block` boxes (their widths are in the break points),
            // and whose lines are horizontal
            let Written::Whole { line_width, indent } = context.written else {
                return None;
            };
            if context.content_sized
                || !context.atom_elements.is_empty()
                || context.flow.is_vertical()
            {
                return None;
            }
            let view = context.view(&store);
            let (_, max_content) = view.intrinsic_widths(Px(indent));
            let extents = context
                .lines
                .iter()
                .map(|line| {
                    (
                        view.line_extent(line),
                        view.leaders_on(line.from_break, line.to_break) > 0,
                    )
                })
                .collect();
            Some(Before {
                paragraph,
                line_width,
                indent,
                max_content,
                base_rtl: context.base_rtl,
                extents,
            })
        })
        .collect()
}

/// Breaks the paragraphs `befores` with their new break points again, and if they have the lines
/// that they had, puts the new break points into their lines and their line boxes where their
/// new extents put them. False if a paragraph has other lines.
fn relines(world: &mut World, befores: &[Before]) -> bool {
    let mut moved: HashMap<Entity, Position> = HashMap::new();
    {
        let mut contexts = world.write_storage::<InlineFormattingContext>();
        let store = world.read_resource::<BreakPointStore>();
        let text_runs = world.read_storage::<TextRun>();
        let intrinsic_sizes = world.read_storage::<IntrinsicSize>();
        let aligns = world.read_storage::<VerticalAlignment>();
        let positions = world.read_storage::<Position>();
        for before in befores {
            let Some(context) = contexts.get_mut(before.paragraph) else {
                return false;
            };
            let view = context.view(&store);
            let Ok(lines) = view.compute_lines_from(
                0,
                umbruch_paginate::paragraph::LineStart::DECENT,
                None,
                Px(before.line_width),
                Px(before.indent),
                &text_runs,
                &intrinsic_sizes,
                &aligns,
            ) else {
                return false;
            };
            // the same lines, and a width of the box that its max-content width does not change
            // (`snap` of the layout of the boxes: a box that is a rounding narrower than it is
            // made as wide as it)
            let (_, max_content) = view.intrinsic_widths(Px(before.indent));
            let snapped = |max| Px(before.line_width) == max;
            if lines.len() != context.lines.len()
                || context.base_rtl != before.base_rtl
                || snapped(before.max_content)
                || snapped(max_content)
                || lines
                    .iter()
                    .zip(&context.lines)
                    .any(|(new, old)| new.height != old.height || new.baseline != old.baseline)
            {
                return false;
            }
            let align = context.resolved_text_align();
            let extents: Vec<(Px, bool)> = lines
                .iter()
                .map(|line| {
                    let extent = view.break_points[line.to_break].advance_before
                        - view.break_points[line.from_break].advance_after
                        + view.break_points[line.to_break].hyphen_width
                        - line.hang.0
                        - line.hang.1;
                    (extent, view.leaders_on(line.from_break, line.to_break) > 0)
                })
                .collect();
            for (index, line) in context.lines.iter().enumerate() {
                let ((old, old_leader), (new, new_leader)) =
                    (before.extents[index], extents[index]);
                if old_leader != new_leader {
                    return false;
                }
                let Some(&position) = positions.get(line.entity) else {
                    continue;
                };
                let mut available = Px(before.line_width);
                if index == 0 {
                    available -= Px(before.indent);
                }
                if let Some(shape) = context.shape.get(index) {
                    available = (available - shape.reduction).max(Px::ZERO);
                }
                let Some((dx, dw)) = shift(align, new_leader, available, position.width, old, new)
                else {
                    return false;
                };
                if dx != Px::ZERO || dw != Px::ZERO {
                    let mut position = position;
                    position.x += dx;
                    position.width = (position.width + dw).max(Px::ZERO);
                    moved.insert(line.entity, position);
                }
            }
            for (line, new) in context.lines.iter_mut().zip(&lines) {
                line.from_break = new.from_break;
                line.to_break = new.to_break;
                line.hang = new.hang;
            }
        }
    }
    if !moved.is_empty() {
        let mut positions = world.write_storage::<Position>();
        for (&entity, &position) in &moved {
            let _ = positions.insert(entity, position);
        }
        world.write_resource::<FragmentTree>().reposition(&moved);
    }
    true
}

/// How far the line box of a line moves and how much wider it gets when the extent of its content
/// goes from `old` to `new`, as the pages place it (`write_lines` of the layout of the pages):
/// `width` is the width of the box. A line with a leader fills the line, and is wider only if
/// its content is. `None` if it cannot be told.
fn shift(
    align: TextAlign,
    leader: bool,
    available: Px,
    width: Px,
    old: Px,
    new: Px,
) -> Option<(Px, Px)> {
    let delta = new - old;
    if leader {
        // (the box is as wide as the line, or as its content if that is wider)
        return if width > old {
            Some((Px::ZERO, new.max(width) - width))
        } else if new >= old {
            Some((Px::ZERO, delta))
        } else {
            None
        };
    }
    Some(match align {
        TextAlign::Left | TextAlign::Start | TextAlign::End => (Px::ZERO, delta),
        TextAlign::Right => (-delta, delta),
        TextAlign::Center => {
            let offset = |width| super::inline::centered_offset(available, width);
            (offset(new) - offset(old), delta)
        }
        TextAlign::Justify => (Px::ZERO, Px::ZERO),
    })
}
