use crate::graph::{PageEdge, PageGraph, PageKey, PageRank, PathSearch, shortest_path_in};
use crate::kernel::PageStart;
use crate::kernel::{ChoiceId, Kernel, PageFill, Solution};
use std::fmt::Debug;

/// The cost of a page, and how the costs of the pages make the cost of a pagination, which a
/// solver minimises.
///
/// A cost is a type of its own, and costs are compared as a whole: a struct of fields in the order
/// of their priority, compared field by field (`#[derive(PartialOrd)]`), says that a violation of
/// a rule is worse than any amount of the cost below it without a number that stands for "very
/// large".
pub trait Objective {
    type Cost: Clone + Debug + PartialOrd;

    /// The cost of a pagination without pages.
    fn zero(&self) -> Self::Cost;

    /// The cost of a page, or `None` if it cannot be used. `is_last` is whether it is the last
    /// page of the document.
    fn page_cost(&self, fill: &PageFill, is_last: bool) -> Option<Self::Cost>;

    /// The cost of a pagination that has the pages so far, with the cost `so_far`, and one page
    /// more, whose cost is `page` and whose number is `index` (the first page has the number 0).
    /// It must not get better when `so_far` or `page` get worse: the sum of costs that are not
    /// negative and the maximum do. The maximum minimises the worst page, as balancing columns
    /// does; then a pagination is not found by its prefix alone, so an objective that takes it
    /// is followed by one that breaks the ties (see [`balance`]).
    fn combine(&self, so_far: &Self::Cost, page: &Self::Cost, index: usize) -> Self::Cost;
}

/// A policy that chooses the pages. It must only return solutions that the kernel accepts:
/// it can only choose among [`Kernel::candidates`].
pub trait Solver {
    fn solve(&self, kernel: &mut Kernel<'_>) -> Solution {
        let mut solution = Solution::default();
        self.solve_into(kernel, &mut solution);
        solution
    }

    /// Like [`solve`](Self::solve), with the solution written into `solution`, so that a caller
    /// keeps one for its solutions.
    fn solve_into(&self, kernel: &mut Kernel<'_>, solution: &mut Solution);
}

/// The cost of a pagination under CSS: what does not fit, a break that is avoided, orphans and
/// widows, footnote policy violations, late footnote starts, page count, footnote splits, and unused space, in priority order.
#[derive(Debug, Copy, Clone, Default, PartialEq, PartialOrd)]
pub struct CssCost {
    /// Pages that an unbreakable item that is taller than the page has to itself.
    pub overflows: u32,
    /// Pages that end at a place where a break should be avoided (`break-inside: avoid`, or
    /// `break-before` or `break-after: avoid`). A break is only avoided if the content fits
    /// otherwise, but content that does not fit on a page is broken anyway.
    pub avoided_breaks: u32,
    /// Pages that have fewer lines of a paragraph at their end than `orphans` or at their start
    /// than `widows`. Violating these is preferred to violating an `avoid` value.
    pub orphans_and_widows: u32,
    /// Unsatisfied line and block footnote constraints.
    pub footnote_policy_violations: u32,
    /// Delays before notes start, measured in physical pages.
    pub footnote_start_delay: u32,
    /// The number of pages. The last page of a part of the document that a forced break ends is
    /// not counted as empty, so without this a part could be given an almost empty page more
    /// whenever that is cheaper in the room that the pages before it have left.
    pub pages: u32,
    /// Footnote splits, summed over all pages.
    pub footnotes: u32,
    /// The sum over the pages of the cube of the room that is left on a page that does not end
    /// the document or at a forced break, in units of 1/[`SLACK_UNIT`](Self::SLACK_UNIT) of a
    /// pixel (see [`CssCost::slack_of`]).
    pub slack: u128,
}

impl CssCost {
    /// The room that is left on a page is counted in whole units of 1/64 px. Positions are
    /// single precision numbers, and the room on a page is a difference of two of them: two ways
    /// to paginate that have the same pages, except that the pages are in another order, would
    /// otherwise differ in their cost by the rounding of those numbers, and a rounding error would
    /// decide between them, not the rule of the solver for paginations of the same cost. In whole
    /// units they cost the same.
    pub const SLACK_UNIT: f64 = 64.0;

    /// The cost of a page that has `room` left: the cube of the room.
    pub fn slack_of(room: f64) -> u128 {
        let units = (room.max(0.0) * Self::SLACK_UNIT).round() as u128;
        units * units * units
    }

    pub fn plus(&self, other: &CssCost) -> CssCost {
        CssCost {
            overflows: self.overflows + other.overflows,
            avoided_breaks: self.avoided_breaks + other.avoided_breaks,
            orphans_and_widows: self.orphans_and_widows + other.orphans_and_widows,
            footnote_policy_violations: self.footnote_policy_violations
                + other.footnote_policy_violations,
            footnote_start_delay: self.footnote_start_delay + other.footnote_start_delay,
            pages: self.pages + other.pages,
            footnotes: self.footnotes + other.footnotes,
            slack: self.slack + other.slack,
        }
    }
}

/// The objective of CSS: pages are filled, and `avoid`, orphans and widows are respected as
/// far as possible.
#[derive(Debug, Copy, Clone)]
pub struct CssObjective {
    /// Whether the document is set from right to left (which pages end a spread).
    pub rtl: bool,
    /// The exchange rate between lines and room: the badness that is worth a whole line of room
    /// (see [`CssObjective::LINE_TOLERANCE`]). A greater value makes the lines of a page cheaper
    /// against its room, so that looser breakings are taken more readily.
    pub line_tolerance: f64,
    /// For the pages of a fragment of a multi-column container, which are its columns: how many
    /// there are. The last one is at the end of the page, the others are in front of a column
    /// break, which is not the page break that `hyphenate-limit-last: page` and `spread` are about.
    pub columns: Option<usize>,
}

impl Default for CssObjective {
    fn default() -> Self {
        CssObjective {
            rtl: false,
            line_tolerance: Self::LINE_TOLERANCE,
            columns: None,
        }
    }
}

impl CssObjective {
    /// How bad a line has to be for a page that is one line short to cost as much as the page
    /// that has the line: TeX's `\tolerance`, the worst badness that a line is allowed to have.
    ///
    /// TeX has no exchange rate between the demerits of lines and the cost of a page, because its
    /// page builder does not change how paragraphs are broken: `\looseness` is what an author
    /// does by hand when a page is a line too long or short, and the author accepts lines that
    /// are as loose as the tolerance allows. This is that, as a rule: the demerits that the lines
    /// of a page have are taken as the room that a page would have to be short of, in lines of the
    /// page, where the square root of the demerits (which are squares, as the badness that
    /// they are made of is) is the badness, and a badness of the tolerance is a whole line.
    pub const LINE_TOLERANCE: f64 = 2000.0;

    /// The room that a page costs for ending after a line that ends in a hyphen where it should
    /// not (`hyphenate-limit-last`), in lines. A page can only avoid it by ending a line early (a
    /// paragraph that is broken in other ways, `looseness`, may have a way that does not end in a
    /// hyphen without a short page), and the room is a cube, so that this many lines is as much
    /// as about 15 pages that end a line early. In the novel of the gallery (365 pages, 25 of
    /// which end in a hyphen), 1.5 lines avoid 10 of the hyphens, 2.5 lines avoid 21 and 6 lines
    /// avoid 24, at the cost of 3, 18 and 22 more pages that end a line early: the rest is
    /// avoided at a price that grows faster than what it gains. TeX's `\brokenpenalty`, but
    /// stronger, because a book that asks for this wants it.
    pub const HYPHEN_END_LINES: f64 = 2.5;

    /// Whether a page of this kind ends a spread: the right page, and the first page, which is
    /// alone (in a document that is set from right to left, the left pages are the ones at the end
    /// of a spread).
    fn ends_spread(&self, kind: crate::PageKind) -> bool {
        match kind {
            crate::PageKind::First => true,
            crate::PageKind::Right => !self.rtl,
            crate::PageKind::Left => self.rtl,
        }
    }

    /// The room that the page costs for ending in a hyphen: the height of that line times
    /// [`HYPHEN_END_LINES`](Self::HYPHEN_END_LINES), if the page is one that its limit is about.
    pub fn hyphen_room(&self, fill: &PageFill) -> f64 {
        let applies = match (fill.hyphen_end, self.columns) {
            (crate::HyphenLimit::None, _) => false,
            (crate::HyphenLimit::Column, _) => true,
            // The columns of a fragment: only the last of them is at the end of a page. Whether
            // that page ends a spread is not known to the fragment (it is not placed yet), so the
            // end of every page counts for `spread`.
            (_, Some(columns)) => fill.index + 1 >= columns,
            (crate::HyphenLimit::Page, None) => true,
            (crate::HyphenLimit::Spread, None) => self.ends_spread(fill.kind),
        };
        if applies {
            Self::HYPHEN_END_LINES * f64::from(fill.hyphen_extent)
        } else {
            0.0
        }
    }

    /// The room on a page that costs as much as the lines of the page that are broken in other ways
    /// than the first (see [`Variants`](crate::Variants)): zero for a page that is not.
    pub fn line_room(&self, fill: &PageFill) -> f64 {
        Self::line_room_at(fill, self.line_tolerance)
    }

    /// [`line_room`](Self::line_room) for an exchange rate.
    pub fn line_room_at(fill: &PageFill, line_tolerance: f64) -> f64 {
        if fill.line_demerits <= 0.0 || fill.line_extent <= 0.0 {
            return 0.0;
        }
        f64::from(fill.line_extent) * fill.line_demerits.sqrt() / line_tolerance
    }
}

impl Objective for CssObjective {
    type Cost = CssCost;

    fn zero(&self) -> CssCost {
        CssCost::default()
    }

    fn page_cost(&self, fill: &PageFill, is_last: bool) -> Option<CssCost> {
        if fill.overflow {
            return Some(CssCost {
                overflows: 1,
                footnote_policy_violations: fill.footnote_policy_violations,
                footnote_start_delay: fill.footnote_start_delay,
                pages: 1,
                ..CssCost::default()
            });
        }
        // A forced break is always taken, but how the page in front of it is filled still
        // matters for the widows of its last paragraph, and it does not matter how empty it is.
        // The last page is allowed to be partially filled.
        let empty_room = if fill.end_kind.is_forced() || is_last {
            0
        } else {
            CssCost::slack_of(fill.spec.block_size as f64 - fill.used as f64)
        };
        let slack = empty_room
            + CssCost::slack_of(self.line_room(fill))
            + CssCost::slack_of(self.hyphen_room(fill));
        Some(CssCost {
            overflows: 0,
            avoided_breaks: u32::from(fill.end_kind == crate::BreakKind::Avoid),
            orphans_and_widows: u32::from(fill.orphan_violation || fill.widow_violation),
            footnote_policy_violations: fill.footnote_policy_violations,
            footnote_start_delay: fill.footnote_start_delay,
            pages: 1,
            footnotes: fill.footnote_penalty,
            slack,
        })
    }

    fn combine(&self, so_far: &CssCost, page: &CssCost, _index: usize) -> CssCost {
        so_far.plus(page)
    }
}

/// The best pagination for an objective: the shortest path through the pages that can start at
/// each place, which is found once for each of them ([`shortest_path`] in the graph of the
/// pages, [`PageGraph`]).
///
/// Where the cost of two paths is the same, the one with the earlier start of the last page
/// wins, like in the least-weight subsequence of the line breaker
/// (`compute_breakpoints`, which the tests of the crate compare it with).
#[derive(Debug, Copy, Clone, Default)]
pub struct ExactSolver<O> {
    pub objective: O,
}

impl<O: Objective> ExactSolver<O> {
    pub fn new(objective: O) -> Self {
        ExactSolver { objective }
    }
}

/// The buffers of the search of the exact solver, which the kernel keeps ([`Kernel::take_search`]).
type PageSearch<C> = PathSearch<PageKey, PageStart, PageEdge, PageRank, C>;

impl<O: Objective> Solver for ExactSolver<O>
where
    O::Cost: 'static,
{
    fn solve_into(&self, kernel: &mut Kernel<'_>, solution: &mut Solution) {
        let first = kernel.first_page();
        let fragment = kernel.is_fragment();
        let objective = &self.objective;
        let mut buffers = kernel.take_search::<PageSearch<O::Cost>>();
        let search = buffers
            .downcast_mut::<PageSearch<O::Cost>>()
            .expect("the buffers are of the type that was asked for");
        let found = {
            let mut graph = PageGraph::new(kernel);
            shortest_path_in(
                &mut graph,
                search,
                objective.zero(),
                &mut |edge: &PageEdge| objective.page_cost(&edge.fill, edge.last),
                &mut |so_far, page, edge| objective.combine(so_far, page, edge.index),
            )
        };
        let Solution { pages, choices } = solution;
        pages.clear();
        choices.clear();
        if found {
            pages.extend_from_slice(search.nodes());
        }
        if pages.is_empty() {
            pages.push(first);
        }
        // the ways to break the paragraphs of the pages, if they are not the first for all
        let edges = if found { search.edges() } else { &[] };
        if edges.iter().any(|edge| edge.fill.choices != ChoiceId::NONE) {
            choices.extend(edges.iter().map(|edge| edge.fill.choices));
        }
        // the solution of a fragment ends with the place where its last page ends
        if fragment {
            if let Some(&end) = search.end() {
                pages.push(end);
            }
        }
        kernel.return_search(buffers);
    }
}

/// The cost of a column of balanced columns: what it breaks and how tall it is, in the order of
/// their priority. A column is only as tall as it takes to respect `avoid` and orphans and
/// widows if it is possible, and a column that cannot is as tall as the content needs.
///
/// The fields are numbers, not counts, because the second step of balancing weighs the columns.
#[derive(Debug, Copy, Clone, Default, PartialEq, PartialOrd)]
pub struct ColumnCost {
    /// 1 for a column that is taller than what it can hold.
    pub overflow: f64,
    /// 1 for a column that ends where it should not (`avoid`).
    pub avoided_break: f64,
    /// 1 for a column with fewer lines of a paragraph at the end than `orphans` or at the start
    /// than `widows`.
    pub orphans_and_widows: f64,
    pub height: f64,
}

impl ColumnCost {
    /// The cost of a column. Its height includes the room that the lines of the column that are
    /// worse than the first ways are worth ([`CssObjective::line_room_at`]): a column that has
    /// looser lines is as costly as a taller one.
    pub fn of(fill: &PageFill, line_tolerance: f64) -> ColumnCost {
        ColumnCost {
            overflow: f64::from(u8::from(fill.overflow)),
            avoided_break: f64::from(u8::from(fill.end_kind == crate::BreakKind::Avoid)),
            orphans_and_widows: f64::from(u8::from(fill.orphan_violation || fill.widow_violation)),
            height: fill.used as f64
                + CssObjective::line_room_at(fill, line_tolerance)
                // (a column that ends in a hyphen that it should not: as much as a taller one)
                + if fill.hyphen_end == crate::HyphenLimit::Column {
                    CssObjective::HYPHEN_END_LINES * f64::from(fill.hyphen_extent)
                } else {
                    0.0
                },
        }
    }

    /// The worse of two costs.
    pub fn max(self, other: ColumnCost) -> ColumnCost {
        if other > self { other } else { self }
    }

    fn plus_weighted(&self, other: &ColumnCost, weight: f64) -> ColumnCost {
        ColumnCost {
            overflow: self.overflow + other.overflow * weight,
            avoided_break: self.avoided_break + other.avoided_break * weight,
            orphans_and_widows: self.orphans_and_widows + other.orphans_and_widows * weight,
            height: self.height + other.height * weight,
        }
    }
}

/// The first step of balancing columns: the least cost of the worst column. A pagination is not
/// found by its prefix alone, so the result is one of the paginations with the least worst
/// column, and [`FullestFirst`] chooses among them.
#[derive(Debug, Copy, Clone)]
pub struct TallestColumn {
    pub line_tolerance: f64,
}

impl Default for TallestColumn {
    fn default() -> Self {
        TallestColumn {
            line_tolerance: CssObjective::LINE_TOLERANCE,
        }
    }
}

impl Objective for TallestColumn {
    type Cost = ColumnCost;

    fn zero(&self) -> ColumnCost {
        ColumnCost::default()
    }

    fn page_cost(&self, fill: &PageFill, _is_last: bool) -> Option<ColumnCost> {
        Some(ColumnCost::of(fill, self.line_tolerance))
    }

    fn combine(&self, so_far: &ColumnCost, page: &ColumnCost, _index: usize) -> ColumnCost {
        so_far.max(*page)
    }
}

/// The second step of balancing columns: among the paginations in which no column costs more
/// than `bound` (the least worst column of the first step), the one with the least sum of the
/// costs of the columns, each weighted by its number plus one: with the same tallest column, the
/// content is in the first columns. It is a sum, so a prefix of a pagination decides.
#[derive(Debug, Copy, Clone)]
pub struct FullestFirst {
    pub bound: ColumnCost,
    pub line_tolerance: f64,
}

impl Objective for FullestFirst {
    type Cost = ColumnCost;

    fn zero(&self) -> ColumnCost {
        ColumnCost::default()
    }

    fn page_cost(&self, fill: &PageFill, _is_last: bool) -> Option<ColumnCost> {
        let cost = ColumnCost::of(fill, self.line_tolerance);
        (cost <= self.bound).then_some(cost)
    }

    fn combine(&self, so_far: &ColumnCost, page: &ColumnCost, index: usize) -> ColumnCost {
        so_far.plus_weighted(page, (index + 1) as f64)
    }
}

/// The columns of a container with the least height of the tallest one, and among those the
/// fullest first columns ([`TallestColumn`], [`FullestFirst`]). The problem should have a limit
/// on its number of pages: the number of columns. The choice among equal ones is the one of the
/// exact solver, so the result is the same every time.
pub fn balance(kernel: &mut Kernel<'_>) -> Solution {
    let mut solution = Solution::default();
    balance_into(kernel, &mut solution, &mut vec![]);
    solution
}

/// Like [`balance`], with the solution written into `solution`, and `pages` for the pages of the
/// first step.
pub fn balance_into(kernel: &mut Kernel<'_>, solution: &mut Solution, pages: &mut Vec<PageFill>) {
    let line_tolerance = kernel.variants().line_tolerance;
    ExactSolver::new(TallestColumn { line_tolerance }).solve_into(kernel, solution);
    if kernel.realize_into(solution, pages).is_err() {
        return;
    }
    let bound = pages
        .iter()
        .map(|fill| ColumnCost::of(fill, line_tolerance))
        .fold(ColumnCost::default(), ColumnCost::max);
    ExactSolver::new(FullestFirst {
        bound,
        line_tolerance,
    })
    .solve_into(kernel, solution);
}
