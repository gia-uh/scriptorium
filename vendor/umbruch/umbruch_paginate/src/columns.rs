//! The columns of one fragment of a container that is split over pages.
//!
//! A multi-column container is a fragmentation context inside the one of the page. The fragment
//! of it on a page has its columns side by side, as many as the container has, each as high as the
//! page lets it be. This is the inner problem of the container: the columns are the pages of a
//! [`Problem`] over the content of the container, and the kernel and the exact solver choose them
//! as they choose pages. [`plan_fragment`] does it for the fragment that starts at a place of the
//! content and has some height available (see `docs/pagination.md`, "Multi-column layout").
//!
//! - The columns of a fragment that does not end the container are as full as they can be. They are
//!   chosen by the exact solver with [`CssObjective`], so that `avoid`, orphans and widows are
//!   kept as far as possible. The fragment ends where its last column does, or at a forced break
//!   of the page level.
//! - The last fragment is balanced with `column-fill: balance` and `balance-all` (only it is
//!   balanced with `balance`), and the columns are filled in turn with `auto`. A fragment that ends
//!   at a forced break of the page level is balanced with `balance-all` only.

use crate::flow::{
    BoxRef, BreakKind, BreakLevel, FloatSide, Item, PageSpec, PageTable, Problem, Variants,
};
use crate::kernel::{Choice, Kernel, PageFill, Solution};
use crate::service::LayoutService;
use crate::solver::{CssObjective, ExactSolver, Solver, balance_into};
use crate::store::Jagged;
use crate::token::{ContainerCut, Position};

/// The value of `column-fill`.
/// https://www.w3.org/TR/css-multicol-1/#cf
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum ColumnFill {
    /// Only the last fragment is balanced.
    #[default]
    Balance,
    /// Every fragment that is not full is balanced: the last one, and one that ends at a forced
    /// break.
    BalanceAll,
    /// The columns are filled in turn.
    Auto,
}

/// The columns of a fragment. A caller keeps one for the plans that it asks for
/// ([`plan_fragment`] writes into it), so that its room is kept.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentPlan {
    /// The start and the end of every column, in the flow of the content. There are fewer columns
    /// than the container has if the content ends sooner. The end of a column is the place where
    /// the next one starts, or the item behind the break that ends the fragment.
    pub columns: Vec<(Position, Position)>,
    /// Where the next fragment starts, or `None` if the content ends in this fragment.
    pub end: Option<ContainerCut>,
    /// The kind of the break that ends the fragment.
    pub end_kind: BreakKind,
    /// The height of the tallest column.
    pub height: f32,
    /// Some column is taller than the height that is available: it has an item that cannot be
    /// split.
    pub overflow: bool,
    /// A column of the fragment ends where it should not, or has too few lines of a paragraph.
    pub avoid_violation: bool,
    pub orphan_violation: bool,
    pub widow_violation: bool,
    /// For every column, the ways to break its paragraphs that are not the first
    /// ([`Variants`]): a list for every column.
    pub choices: Jagged<Choice>,
    /// The extent that the content of every column has, with the floats in it.
    pub used: Vec<f32>,
    /// The floats in every column, in order: the ones that waited for a column first. The ones at
    /// the top are above the content of the column and the ones at the bottom below it. A list for
    /// every column.
    pub floats: Jagged<(BoxRef, FloatSide)>,
    /// The room that the floats of every column take (`used` has it, too).
    pub floats_used: Vec<f32>,
}

impl Default for FragmentPlan {
    fn default() -> Self {
        FragmentPlan {
            columns: Vec::new(),
            end: None,
            end_kind: BreakKind::Allowed,
            height: 0.0,
            overflow: false,
            avoid_violation: false,
            orphan_violation: false,
            widow_violation: false,
            choices: Jagged::default(),
            used: Vec::new(),
            floats: Jagged::default(),
            floats_used: Vec::new(),
        }
    }
}

impl FragmentPlan {
    /// The plan of no columns, with the room kept.
    fn clear(&mut self) {
        self.columns.clear();
        self.end = None;
        self.end_kind = BreakKind::Allowed;
        self.height = 0.0;
        self.overflow = false;
        self.avoid_violation = false;
        self.orphan_violation = false;
        self.widow_violation = false;
        self.choices.clear();
        self.used.clear();
        self.floats.clear();
        self.floats_used.clear();
    }
}

/// The buffers of [`plan_fragment`], which it keeps in the storage of the kernels
/// ([`Workspace`](crate::Workspace)).
#[derive(Default)]
pub(crate) struct PlanScratch {
    /// The items of the problems of the columns.
    items: Vec<Item>,
    solution: Solution,
    /// The pages of the first step of balancing.
    first_step: Vec<PageFill>,
    /// The columns as full as they can be, and the ones of another try.
    found: Planned,
    other: Planned,
}

/// Columns that are chosen for the content.
#[derive(Default)]
struct Planned {
    fills: Vec<PageFill>,
    columns: Vec<(Position, Position)>,
    choices: Jagged<Choice>,
    floats: Jagged<(BoxRef, FloatSide)>,
    /// Whether the content ends in the columns.
    ended: bool,
    /// The first float that waits after the last column.
    waiting: Option<usize>,
}

impl Planned {
    /// Takes the columns of the pages `fills` of the solution of the kernel.
    fn record(&mut self, kernel: &Kernel<'_>, solution: &Solution) {
        self.columns.clear();
        self.columns.extend(
            solution
                .pages
                .iter()
                .zip(&self.fills)
                .map(|(page, fill)| (kernel.position(page.at), kernel.position(fill.end))),
        );
        self.ended = self
            .fills
            .last()
            .is_some_and(|fill| kernel.ends_document(fill));
        self.choices.clear();
        self.floats.clear();
        for fill in &self.fills {
            for &choice in kernel.choices(fill.choices) {
                self.choices.push_growing(choice);
            }
            self.choices.end_list_growing();
            for float in kernel.float_boxes_of(fill.placed) {
                self.floats.push_growing(float);
            }
            self.floats.end_list_growing();
        }
        // the floats that wait after the last column go on in the next fragment
        self.waiting = self
            .fills
            .last()
            .and_then(|fill| kernel.floats(fill.carry).first().copied());
    }
}

/// The storage of `plan_fragment`, from the storage that the service lends to kernels.
fn take_scratch(service: &mut dyn LayoutService) -> PlanScratch {
    let mut workspace = service.take_workspace();
    let scratch = std::mem::take(&mut workspace.plan);
    service.return_workspace(workspace);
    scratch
}

fn return_scratch(service: &mut dyn LayoutService, scratch: PlanScratch) {
    let mut workspace = service.take_workspace();
    workspace.plan = scratch;
    service.return_workspace(workspace);
}

/// The columns that the content of a container has in the fragment that starts at `from`
/// (`None`: at the start of the container), written into `plan`.
///
/// `items` is the flow of the content of the container, as `inline` wide as a column; the service
/// answers for it. The fragment has `columns` columns of at most `available` height. `bottom` is
/// what is added to the fragment if it ends the container (the padding and the border at the
/// bottom): the content of the last fragment is balanced in `available - bottom`.
#[allow(clippy::too_many_arguments)]
pub fn plan_fragment(
    service: &mut dyn LayoutService,
    items: &[Item],
    columns: usize,
    inline: f32,
    from: Option<ContainerCut>,
    available: f32,
    bottom: f32,
    fill: ColumnFill,
    variants: Variants,
    plan: &mut FragmentPlan,
) {
    plan.clear();
    let start = from.map_or(Position::Item(0), ContainerCut::position);
    let waiting = from.and_then(|cut| cut.waiting).map(|item| item as usize);
    // (floats that wait get columns of their own at the end of the content)
    if matches!(start, Position::Item(item) if item >= items.len()) && waiting.is_none() {
        return;
    }
    let mut scratch = take_scratch(service);
    plan_in(
        service,
        items,
        columns,
        inline,
        start,
        waiting,
        available,
        bottom,
        fill,
        variants,
        plan,
        &mut scratch,
    );
    return_scratch(service, scratch);
}

#[allow(clippy::too_many_arguments)]
fn plan_in(
    service: &mut dyn LayoutService,
    items: &[Item],
    columns: usize,
    inline: f32,
    start: Position,
    waiting: Option<usize>,
    available: f32,
    bottom: f32,
    fill: ColumnFill,
    variants: Variants,
    plan: &mut FragmentPlan,
    scratch: &mut PlanScratch,
) {
    let columns = columns.max(1);
    let table = |block_size: f32| {
        PageTable::uniform(PageSpec {
            inline_size: inline,
            block_size: block_size.max(0.0),
        })
    };
    let PlanScratch {
        items: owned,
        solution,
        first_step,
        found,
        other,
    } = scratch;
    // the problem of the columns of the content `items[..content]`, in the buffer of the items
    let problem = |owned: &mut Vec<Item>, block_size: f32, content: usize| {
        let mut items_of = std::mem::take(owned);
        items_of.clear();
        items_of.extend_from_slice(&items[..content]);
        Problem::new(table(block_size), items_of)
            .with_variants(variants.extra, variants.tolerance)
            .with_line_tolerance(variants.line_tolerance)
            .with_level(BreakLevel::Column)
            .with_page_limit(columns)
            .starting_at(start)
            .with_waiting(waiting)
    };
    let chosen = |service: &mut dyn LayoutService,
                  owned: &mut Vec<Item>,
                  solution: &mut Solution,
                  into: &mut Planned,
                  block_size: f32| {
        let problem = problem(owned, block_size, items.len()).as_fragment();
        let ok = {
            let mut kernel = Kernel::new(&problem, service);
            ExactSolver::new(CssObjective {
                columns: Some(columns),
                ..CssObjective::default()
            })
            .solve_into(&mut kernel, solution);
            let ok = kernel.realize_into(solution, &mut into.fills).is_ok();
            if ok {
                into.record(&kernel, solution);
            }
            ok
        };
        *owned = problem.items;
        ok
    };

    // The columns of a fragment that is as full as it can be. A fragment that ends the container
    // has the padding and the border at the bottom, too, so it has less room.
    let room = (available - bottom).max(0.0);
    if !chosen(service, owned, solution, found, room) {
        // All the content in one column: what is left if the columns cannot be chosen.
        plan.columns.push((start, Position::Item(items.len())));
        plan.height = available.max(0.0);
        return;
    }
    // there is no room for the bottom edge, but there is for the content: the container does not
    // end here, either (the content of the last fragment is in `room`)
    if !found.ended
        && bottom > 0.0
        && chosen(service, owned, solution, other, available)
        && !other.ended
    {
        std::mem::swap(found, other);
    }
    let (ended, waiting_out) = (found.ended, found.waiting);
    // (how the last column ends is how the fragment does, whatever the columns are made into)
    let end_kind = if ended {
        BreakKind::Allowed
    } else {
        found
            .fills
            .last()
            .map_or(BreakKind::Allowed, |fill| fill.end_kind)
    };

    // Where the fragment ends in the content, and whether it ends at a forced break of the page
    // level (which is behind the item that is the end of the last column).
    let last_end = found.columns.last().map(|&(_, end)| end);
    let forced_page_break = match last_end {
        Some(Position::Item(item)) if item > 0 && !ended => {
            matches!(items[item - 1], Item::Break { kind, level: BreakLevel::Page } if kind.is_forced())
        }
        _ => false,
    };
    let balanced = match fill {
        ColumnFill::Auto => false,
        ColumnFill::Balance => ended,
        ColumnFill::BalanceAll => ended || forced_page_break,
    };
    if balanced {
        // the content up to the end of the container or up to the break
        let content = match last_end {
            Some(Position::Item(item)) if forced_page_break => item - 1,
            _ => items.len(),
        };
        let size = if ended { room } else { available };
        let problem = problem(owned, size, content).with_page_breaks();
        {
            let mut kernel = Kernel::new(&problem, service);
            balance_into(&mut kernel, solution, first_step);
            if kernel.realize_into(solution, &mut other.fills).is_ok() {
                other.record(&kernel, solution);
                // the last column ends where the fragment does
                if let (Some(entry), Some(last)) = (other.columns.last_mut(), last_end) {
                    entry.1 = last;
                }
                std::mem::swap(found, other);
            }
        }
        *owned = problem.items;
    }

    plan.end = match last_end {
        Some(_) if ended => None,
        Some(position) => Some(ContainerCut::of(position).with_waiting(waiting_out)),
        None => None,
    };
    plan.end_kind = end_kind;
    let count = found.fills.len();
    for (index, fill) in found.fills.iter().enumerate() {
        plan.orphan_violation |= fill.orphan_violation;
        plan.widow_violation |= fill.widow_violation;
        // (how the last column ends is how the fragment does)
        plan.avoid_violation |= fill.end_kind == BreakKind::Avoid && index + 1 < count;
        plan.overflow |= fill.overflow;
        plan.height = plan.height.max(fill.used);
        plan.used.push(fill.used);
        plan.floats_used.push(fill.floats_used);
    }
    plan.columns.extend_from_slice(&found.columns);
    for choices in found.choices.iter() {
        for &choice in choices {
            plan.choices.push_growing(choice);
        }
        plan.choices.end_list_growing();
    }
    for floats in found.floats.iter() {
        for &float in floats {
            plan.floats.push_growing(float);
        }
        plan.floats.end_list_growing();
    }
}
