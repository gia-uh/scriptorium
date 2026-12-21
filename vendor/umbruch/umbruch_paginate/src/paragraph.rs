//! Contains an algorithm for Knuth-style optimal paragraph formatting

use crate::store::{self, Jagged};

#[cfg(test)]
#[derive(Default, Copy, Clone)]
struct Node {
    position: usize,
    weight: f64,
    previous: Option<usize>,
}

#[derive(Debug, Copy, Clone, Default)]
pub struct BreakOpportunity {
    pub forced: bool,
    /// A break that `overflow-wrap` allows inside of a word. A line only ends at one if it holds
    /// no other break opportunity and one more character would not fit on it: the word does not
    /// fit on a line, so it is broken at the end of the line. Such a line is not justified.
    pub emergency: bool,
    pub hyphen: bool,
    pub penalty: i32,
    /// For the last opportunity of a paragraph: the demerits of its last line for following a line
    /// that ends in a hyphen (TeX's `\finalhyphendemerits`; [`FINAL_HYPHEN_DEMERITS`] if `None`).
    pub final_hyphen_demerits: Option<f64>,
}

#[derive(Debug, Copy, Clone, Default)]
pub struct GlueTotals {
    pub stretch: f64,
    pub shrink: f64,
}

/// The room that the searches for the breaks of a paragraph work and write their breakings in.
/// The layout service makes it and keeps it for all the paragraphs it breaks; a search never
/// allocates, and says what it needs instead ([`WorkspaceFull`]) when the room is too small.
#[derive(Default)]
pub struct SearchWorkspace {
    paths: Vec<Option<ParagraphNode>>,
    counted: Vec<Option<CountedNode>>,
    forced_prefix: Vec<usize>,
    /// Whether a line can end at an opportunity (TeX's active nodes): the search only looks at
    /// lines that start at one of these.
    reachable: Vec<bool>,
    line_widths: Vec<f64>,
    breakings: Jagged<BrokenLine>,
}

/// What a search needs of a [`SearchWorkspace`] that has less room: the lengths of its buffers.
/// The search can tell the room for the lines of the optimum only after it has found it, so it
/// can need more after a second try.
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceFull {
    paths: usize,
    counted: usize,
    forced_prefix: usize,
    reachable: usize,
    line_widths: usize,
    breakings: usize,
    lines: usize,
}

impl WorkspaceFull {
    fn fits(&self, workspace: &SearchWorkspace) -> bool {
        workspace.paths.capacity() >= self.paths
            && workspace.counted.capacity() >= self.counted
            && workspace.forced_prefix.capacity() >= self.forced_prefix
            && workspace.reachable.capacity() >= self.reachable
            && workspace.line_widths.capacity() >= self.line_widths
            && workspace.breakings.holds(self.breakings, self.lines)
    }
}

impl SearchWorkspace {
    /// An empty workspace: the first search says what it needs.
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the room that a search asked for. This allocates: it is for the service. The
    /// breakings of the last search are gone.
    pub fn reserve(&mut self, full: &WorkspaceFull) {
        fn grow<T>(buffer: &mut Vec<T>, len: usize) {
            if buffer.capacity() < len {
                store::reserve(buffer, len);
            }
        }
        grow(&mut self.paths, full.paths);
        grow(&mut self.counted, full.counted);
        grow(&mut self.forced_prefix, full.forced_prefix);
        grow(&mut self.reachable, full.reachable);
        grow(&mut self.line_widths, full.line_widths);
        self.breakings.clear();
        self.breakings.reserve(full.breakings, full.lines);
    }

    /// The breakings that the last search found (see [`break_paragraph`]).
    pub fn breakings(&self) -> &Jagged<BrokenLine> {
        &self.breakings
    }
}

/// The badness of a line that the breaker could not set: `line_badness` is clamped to it, and the
/// line's spaces are stretched or shrunk far beyond their glue, which reads as a gap in the
/// paragraph or as a line that stops short of the measure.
pub const INF_BADNESS: f64 = 10_000.0;

/// The worst badness of a justified line that a breaking without unsettable lines may have: TeX's
/// `\tolerance`.
pub const TOLERANCE: f64 = 200.0;

/// What every line of a paragraph may stretch beyond the stretch of its own glue when no breaking
/// keeps it under [`TOLERANCE`]: TeX's `\emergencystretch`, as fractions of the line width, tried
/// in this order. It is what spreads the slack of a paragraph that cannot be set well over several
/// lines instead of leaving it all to one.
pub const EMERGENCY_STRETCH: [f64; 6] = [0.02, 0.05, 0.1, 0.2, 0.4, 0.8];

/// How the breaker chooses among the ways to break a paragraph.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum LineQuality {
    /// The breaking of the least demerits, as TeX's first pass makes it: a line that cannot be set
    /// is one the algorithm is willing to pay for.
    #[default]
    LeastDemerits,
    /// The breaking of the least demerits among those that have no line above [`TOLERANCE`], where
    /// the paragraph has such a breaking: TeX's second pass, with [`EMERGENCY_STRETCH`] spread over
    /// the lines. Falls back to the breaking of the least demerits.
    Settable,
}

/// Finds the breakings of a paragraph, and writes them into `workspace` (see
/// [`SearchWorkspace::breakings`]): the one with the least demerits first, and then, if `extra`
/// is not 0, the ones that have the least demerits for their number of lines, for the numbers of
/// lines from `extra` fewer to `extra` more than the optimum has, like what TeX's `\looseness`
/// asks for. They follow by their number of lines. A number of lines that no breaking has (the
/// lines cannot be made longer or shorter than they are, or a forced break needs more) has no
/// breaking in the result.
///
/// `line_metrics` returns the natural width and the total stretch and shrink of glue strictly
/// inside the line. Glue at a break is discarded by the caller and must not be included. A line
/// that starts at an earlier break and ends at the same one is no narrower when it shrinks
/// (its natural width less its shrink is not smaller): the search looks at the lines that end at
/// a break from the shortest on, and stops at the first that cannot shrink to the widest line.
///
/// The first `shaped` lines have widths of their own, like the lines of TeX's `\parshape` (a
/// paragraph that wraps around a float). `line_width(line, from)` is the width of the line that is
/// the number `line` (counted from the start of the breaking) and starts at the break `from`; it
/// is asked for the numbers up to `shaped` only, and the width of `shaped` is the one of all the
/// lines after the shaped ones. The search keeps the number of the line, up to `shaped`, as a part
/// of its state, so it takes `shaped + 1` times as long. The search for the other numbers of
/// lines takes `extra` + the number of lines of the optimum times as long as the optimum.
///
/// The paragraph follows a line `start`. `ends_paragraph` is whether the last opportunity is the
/// end of the paragraph. If it is not, the part of a paragraph that ends at a cut is broken: its
/// last line is a line like the others (it is not a short last line that is allowed to be ragged,
/// and it has no demerits for following a hyphen as the last line of a paragraph has), and it
/// ends at the last opportunity.
///
/// If the workspace has too little room, nothing is found: the caller gives the error to
/// [`SearchWorkspace::reserve`] and searches again.
#[allow(clippy::too_many_arguments)]
pub fn break_paragraph(
    opportunities: &[BreakOpportunity],
    mut line_metrics: impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
    mut line_width: impl FnMut(usize, usize) -> f64,
    shaped: usize,
    start: LineStart,
    ends_paragraph: bool,
    extra: u32,
    quality: LineQuality,
    workspace: &mut SearchWorkspace,
) -> Result<(), WorkspaceFull> {
    workspace.breakings.clear();
    let count = opportunities.len();
    let breakings = 2 * extra as usize + 1;
    let mut full = WorkspaceFull {
        paths: STATE_COUNT * (shaped + 1) * count,
        counted: 0,
        forced_prefix: count + 1,
        reachable: count,
        line_widths: (shaped + 1) * count.saturating_sub(1),
        breakings,
        // (a line ends at least one opportunity after it starts; a paragraph that cannot be broken
        // is one line)
        lines: breakings * count.saturating_sub(1).max(1),
    };
    if !full.fits(workspace) {
        return Err(full);
    }
    lines_shaped_in(
        opportunities,
        &mut line_metrics,
        &mut line_width,
        shaped,
        start,
        ends_paragraph,
        quality,
        workspace,
    );
    let optimum = workspace.breakings.get(0);
    let optimum_lines = optimum.len();
    if extra == 0
        || count < 2
        || optimum_lines == 0
        || optimum.iter().any(|line| line.demerits.is_infinite())
    {
        return Ok(());
    }
    full.counted = STATE_COUNT * (optimum_lines + extra as usize + 1) * count;
    if !full.fits(workspace) {
        workspace.breakings.clear();
        return Err(full);
    }
    variants_shaped_in(
        opportunities,
        line_metrics,
        line_width,
        shaped,
        start,
        ends_paragraph,
        extra,
        optimum_lines,
        workspace,
    );
    Ok(())
}

/// Ends a breaking whose lines were pushed from the last to the first, with the demerits that the
/// paths have up to their end: puts the lines in order, and the demerits of every line are what
/// it adds.
fn finish(breakings: &mut Jagged<BrokenLine>) {
    let lines = breakings.open_list();
    lines.reverse();
    let mut before = 0.0;
    for line in lines {
        let cumulative = line.demerits;
        line.demerits = cumulative - before;
        before = cumulative;
    }
    breakings.end_list();
}

#[derive(Debug, Copy, Clone)]
struct ParagraphNode {
    demerits: f64,
    /// The badness of the line that ends at the node.
    badness: f64,
    previous: Option<(usize, usize)>,
}

const FITNESS_CLASSES: usize = 4;
const HYPHEN_STATES: usize = 2;
const STATE_COUNT: usize = FITNESS_CLASSES * HYPHEN_STATES;
const LINE_PENALTY: f64 = 10.0;
const ADJACENT_FITNESS_DEMERITS: f64 = 3_000.0;
const DOUBLE_HYPHEN_DEMERITS: f64 = 10_000.0;
/// What the line before the last line of a paragraph has for ending in a hyphen, as in TeX.
pub const FINAL_HYPHEN_DEMERITS: f64 = 5_000.0;

/// What the line in front of the first line is, for a paragraph that does not start where the
/// breaking starts: the breaker looks at the line before for the demerits of two lines of very
/// different tightness in a row and of two hyphens in a row, as TeX does within a paragraph.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct LineStart {
    /// The fitness class of the line in front (0 tight, 1 decent, 2 loose, 3 very loose).
    pub fitness: u8,
    /// Whether the line in front ends in a hyphen.
    pub hyphen: bool,
}

impl LineStart {
    /// The fitness class of a line that is neither tight nor loose, which is what the line in front
    /// of the first line of a paragraph is taken to be.
    pub const DECENT: u8 = 1;
    /// The start of a paragraph: there is no line in front.
    pub const PARAGRAPH: LineStart = LineStart {
        fitness: Self::DECENT,
        hyphen: false,
    };
}

/// A line of a breaking of a paragraph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrokenLine {
    /// The break opportunities where the line starts and ends.
    pub from: usize,
    pub to: usize,
    /// The fitness class of the line (0 tight, 1 decent, 2 loose, 3 very loose).
    pub fitness: u8,
    /// The demerits of the line, counted as the breaker counts them: they include those that it
    /// has for following a line of another fitness class and for following a hyphen, so that the
    /// demerits of the lines of a page are the demerits of that part of the paragraph. A line that
    /// no breaking can have has no demerits that mean anything (`f64::INFINITY`).
    pub demerits: f64,
    /// The badness of the line, which TeX's `\tolerance` is about: 100 times the cube of how far
    /// its spaces stretch or shrink (the adjustment ratio), at most 10 000. The last line of a
    /// paragraph that is allowed to be short has none.
    pub badness: f64,
}

/// Writes the breaking with the least demerits into the workspace, which has the room for it.
/// One pass of the search: the breaking of the least demerits that ends no line above `tolerance`,
/// with `emergency_stretch` added to the stretch of every line. False if no breaking reaches the
/// end of the paragraph.
#[allow(clippy::too_many_arguments)]
fn lines_pass(
    opportunities: &[BreakOpportunity],
    mut line_metrics: impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
    mut line_width: impl FnMut(usize, usize) -> f64,
    shaped: usize,
    start: LineStart,
    ends_paragraph: bool,
    tolerance: f64,
    emergency_stretch: f64,
    workspace: &mut SearchWorkspace,
) -> bool {
    let SearchWorkspace {
        paths,
        forced_prefix,
        reachable,
        line_widths,
        breakings,
        ..
    } = workspace;
    if opportunities.len() < 2 {
        breakings.end_list();
        return true;
    }

    // (a state is the number of the line, up to `shaped`, and then the fitness class and the hyphen)
    let slots = STATE_COUNT * (shaped + 1);
    // (one buffer for all of them: the slots of the break `index` start at `index * slots`)
    store::fill(paths, slots * opportunities.len(), None)
        .expect("the room for the paths was checked");
    fill_forced_prefix(opportunities, forced_prefix);
    // (the width of the line `line` from `from` is at `line * (opportunities.len() - 1) + from`)
    let starts = opportunities.len() - 1;
    fill_line_widths(shaped, starts, &mut line_width, line_widths);
    let initial_state = state_index(
        usize::from(start.fitness).min(FITNESS_CLASSES - 1),
        start.hyphen,
    );
    paths[initial_state] = Some(ParagraphNode {
        demerits: 0.0,
        badness: 0.0,
        previous: None,
    });
    store::fill(reachable, opportunities.len(), false)
        .expect("the room for the opportunities was checked");
    reachable[0] = true;

    let search = Search {
        opportunities,
        ends_paragraph,
        tolerance,
        emergency_stretch,
        widest: widest(line_widths),
        forced_prefix,
        line_widths,
        starts,
    };
    for to in 1..opportunities.len() {
        for from in (0..to).rev() {
            let span = match search.span(from, to, reachable, &mut line_metrics) {
                Candidate::Stop => break,
                Candidate::Skip => continue,
                Candidate::Line(span) => span,
            };
            for line in 0..=shaped {
                let Some(cost) = search.cost(from, to, line, &span) else {
                    continue;
                };
                let next_line = (line + 1).min(shaped);

                for previous_state in 0..STATE_COUNT {
                    let previous_slot = line * STATE_COUNT + previous_state;
                    let Some(previous) = paths[from * slots + previous_slot] else {
                        continue;
                    };
                    let demerits = search.demerits(to, previous.demerits, previous_state, &cost);
                    let next_slot = next_line * STATE_COUNT
                        + state_index(cost.fitness, opportunities[to].hyphen);
                    let current = paths[to * slots + next_slot]
                        .map(|node| (node.demerits, node.previous.map(|(start, _)| start)));
                    if replaces(demerits, current, from) {
                        reachable[to] = true;
                        paths[to * slots + next_slot] = Some(ParagraphNode {
                            demerits,
                            badness: cost.badness,
                            previous: Some((from, previous_slot)),
                        });
                    }
                }
            }
        }
    }

    let last = opportunities.len() - 1;
    let Some((mut state, _)) = paths[last * slots..(last + 1) * slots]
        .iter()
        .enumerate()
        .filter_map(|(state, node)| node.map(|node| (state, node.demerits)))
        .min_by(|left, right| left.1.total_cmp(&right.1))
    else {
        return false;
    };

    // the lines from the last to the first, with the demerits of the paths up to their ends
    let mut index = last;
    while let Some(node) = paths[index * slots + state] {
        let Some((previous_index, previous_state)) = node.previous else {
            break;
        };
        breakings.push(BrokenLine {
            from: previous_index,
            to: index,
            fitness: decode_state(state % STATE_COUNT).0 as u8,
            demerits: node.demerits,
            badness: node.badness,
        });
        (index, state) = (previous_index, previous_state);
    }
    finish(breakings);
    true
}

/// The breaking of a paragraph, in the quality that the caller asks for ([`LineQuality`]).
#[allow(clippy::too_many_arguments)]
fn lines_shaped_in(
    opportunities: &[BreakOpportunity],
    mut line_metrics: impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
    mut line_width: impl FnMut(usize, usize) -> f64,
    shaped: usize,
    start: LineStart,
    ends_paragraph: bool,
    quality: LineQuality,
    workspace: &mut SearchWorkspace,
) {
    workspace.breakings.clear();
    // (both qualities start from the breaking of the least demerits)
    let found = lines_pass(
        opportunities,
        &mut line_metrics,
        &mut line_width,
        shaped,
        start,
        ends_paragraph,
        f64::INFINITY,
        0.0,
        workspace,
    );
    if !found {
        let last = opportunities.len().saturating_sub(1);
        workspace.breakings.push(BrokenLine {
            from: 0,
            to: last,
            fitness: LineStart::DECENT,
            demerits: f64::INFINITY,
            badness: f64::INFINITY,
        });
        workspace.breakings.end_list();
        return;
    }
    if quality == LineQuality::LeastDemerits
        || workspace
            .breakings
            .get(0)
            .iter()
            .all(|line| line.badness < INF_BADNESS)
    {
        return;
    }
    // The paragraph has a line that cannot be set. Break it again where no line is above
    // `TOLERANCE`, with the emergency stretch of the ladder spread over the lines: the slack that
    // one line could not take is shared, which is TeX's second pass with `\emergencystretch`. The
    // breaking of the least demerits is kept if no such breaking exists.
    let width = line_width(0, 0).max(0.0);
    for fraction in EMERGENCY_STRETCH {
        workspace.breakings.clear();
        if lines_pass(
            opportunities,
            &mut line_metrics,
            &mut line_width,
            shaped,
            start,
            ends_paragraph,
            TOLERANCE,
            fraction * width,
            workspace,
        ) {
            return;
        }
    }
    workspace.breakings.clear();
    lines_pass(
        opportunities,
        &mut line_metrics,
        &mut line_width,
        shaped,
        start,
        ends_paragraph,
        f64::INFINITY,
        0.0,
        workspace,
    );
}

#[derive(Debug, Copy, Clone)]
struct CountedNode {
    demerits: f64,
    /// The badness of the line that ends at the node.
    badness: f64,
    /// The break, the state and the number of lines of the node in front.
    previous: Option<(usize, usize, usize)>,
}

#[allow(clippy::too_many_arguments)]
fn variants_shaped_in(
    opportunities: &[BreakOpportunity],
    mut line_metrics: impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
    mut line_width: impl FnMut(usize, usize) -> f64,
    shaped: usize,
    start: LineStart,
    ends_paragraph: bool,
    extra: u32,
    optimum_lines: usize,
    workspace: &mut SearchWorkspace,
) {
    let max_lines = optimum_lines + extra as usize;
    let min_lines = optimum_lines.saturating_sub(extra as usize).max(1);
    let count = opportunities.len();
    let width = max_lines + 1;
    let slots = STATE_COUNT * width;
    // (the slots of the break `index` start at `index * slots`)
    let slot = |state: usize, lines: usize| state * width + lines;

    let SearchWorkspace {
        counted: paths,
        forced_prefix,
        reachable,
        line_widths,
        breakings,
        ..
    } = workspace;
    store::fill(paths, slots * count, None).expect("the room for the paths was checked");
    fill_forced_prefix(opportunities, forced_prefix);
    let starts = count - 1;
    fill_line_widths(shaped, starts, &mut line_width, line_widths);
    let initial_state = state_index(
        usize::from(start.fitness).min(FITNESS_CLASSES - 1),
        start.hyphen,
    );
    paths[slot(initial_state, 0)] = Some(CountedNode {
        demerits: 0.0,
        badness: 0.0,
        previous: None,
    });
    store::fill(reachable, count, false).expect("the room for the opportunities was checked");
    reachable[0] = true;

    let search = Search {
        opportunities,
        ends_paragraph,
        tolerance: f64::INFINITY,
        emergency_stretch: 0.0,
        widest: widest(line_widths),
        forced_prefix,
        line_widths,
        starts,
    };
    for to in 1..count {
        for from in (0..to).rev() {
            let span = match search.span(from, to, reachable, &mut line_metrics) {
                Candidate::Stop => break,
                Candidate::Skip => continue,
                Candidate::Line(span) => span,
            };
            for previous_state in 0..STATE_COUNT {
                for lines_before in 0..max_lines {
                    let Some(previous) = paths[from * slots + slot(previous_state, lines_before)]
                    else {
                        continue;
                    };
                    let Some(cost) = search.cost(from, to, lines_before.min(shaped), &span) else {
                        continue;
                    };
                    let demerits = search.demerits(to, previous.demerits, previous_state, &cost);
                    let next = slot(
                        state_index(cost.fitness, opportunities[to].hyphen),
                        lines_before + 1,
                    );
                    let current = paths[to * slots + next]
                        .map(|node| (node.demerits, node.previous.map(|(start, _, _)| start)));
                    if replaces(demerits, current, from) {
                        reachable[to] = true;
                        paths[to * slots + next] = Some(CountedNode {
                            demerits,
                            badness: cost.badness,
                            previous: Some((from, previous_state, lines_before)),
                        });
                    }
                }
            }
        }
    }

    let last = count - 1;
    for lines in min_lines..=max_lines {
        if lines == optimum_lines {
            continue;
        }
        let Some((mut state, _)) = (0..STATE_COUNT)
            .filter_map(|state| {
                paths[last * slots + slot(state, lines)].map(|node| (state, node.demerits))
            })
            .min_by(|left, right| left.1.total_cmp(&right.1))
        else {
            continue;
        };
        let (mut index, mut lines_left) = (last, lines);
        while let Some(node) = paths[index * slots + slot(state, lines_left)] {
            let Some((previous_index, previous_state, previous_lines)) = node.previous else {
                break;
            };
            breakings.push(BrokenLine {
                from: previous_index,
                to: index,
                fitness: decode_state(state).0 as u8,
                demerits: node.demerits,
                badness: node.badness,
            });
            (index, state, lines_left) = (previous_index, previous_state, previous_lines);
        }
        finish(breakings);
    }
}

/// What both searches (`lines_shaped_in` and `variants_shaped_in`) share: which lines they look at
/// and what a line costs. They differ in the states they keep paths for.
struct Search<'a> {
    opportunities: &'a [BreakOpportunity],
    ends_paragraph: bool,
    /// The worst badness of a justified line that the search takes ([`TOLERANCE`], or none).
    tolerance: f64,
    /// Stretch added to the glue of every line ([`EMERGENCY_STRETCH`]).
    emergency_stretch: f64,
    /// The widest of the line widths.
    widest: f64,
    forced_prefix: &'a [usize],
    line_widths: &'a [f64],
    /// The width of the line `line` from `from` is at `line * starts + from` in `line_widths`.
    starts: usize,
}

/// The line from a break to another, as far as the widths of its line go.
struct LineSpan {
    natural_width: f64,
    glue: GlueTotals,
    /// What one more piece does to a line that ends at an emergency break.
    with_next: Option<(f64, GlueTotals)>,
}

enum Candidate {
    /// No line that starts at `from` or before ends at `to`.
    Stop,
    /// No line starts at `from` (or none can be measured).
    Skip,
    Line(LineSpan),
}

/// What a line costs apart from the paths in front of it.
struct LineCost {
    badness: f64,
    fitness: usize,
}

impl Search<'_> {
    /// Whether `to` is the end of the paragraph.
    fn is_last(&self, to: usize) -> bool {
        self.ends_paragraph && to + 1 == self.opportunities.len()
    }

    /// Looks at the line from `from` to `to`. The lines that end at `to` are looked at from the
    /// shortest on: a forced break before one, or one that is too wide, ends the lines that start
    /// further back too.
    #[inline(always)]
    fn span(
        &self,
        from: usize,
        to: usize,
        reachable: &[bool],
        line_metrics: &mut impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
    ) -> Candidate {
        if self.forced_prefix[to] != self.forced_prefix[from + 1] {
            return Candidate::Stop;
        }
        // a line that ends at an emergency break holds no other break (it is part of one word)
        if self.opportunities[to].emergency
            && from + 1 < to
            && !self.opportunities[from + 1].emergency
        {
            return Candidate::Stop;
        }
        // (no line ends at `from`: none can start there)
        if !reachable[from] {
            return Candidate::Skip;
        }
        let Some((natural_width, glue)) = line_metrics(from, to) else {
            return Candidate::Skip;
        };
        if too_wide(from, to, natural_width, glue, self.widest) {
            return Candidate::Stop;
        }
        let with_next = if self.opportunities[to].emergency && to + 1 < self.opportunities.len() {
            line_metrics(from, to + 1)
        } else {
            None
        };
        Candidate::Line(LineSpan {
            natural_width,
            glue,
            with_next,
        })
    }

    /// The badness and the fitness class of the line from `from` to `to` as the number `line`
    /// (up to the shaped lines), or `None` if it is not one the search takes.
    #[inline(always)]
    fn cost(&self, from: usize, to: usize, line: usize, span: &LineSpan) -> Option<LineCost> {
        let width = self.line_widths[line * self.starts + from];
        let delta = width - span.natural_width;
        let glue = span.glue;
        // A line that cannot be shortened enough is overfull. Like TeX does in its last
        // resort, accept it only for the smallest piece that can end a line, so that a word
        // wider than the line gets a line of its own with the worst possible badness.
        let overfull = delta < 0.0 && (glue.shrink <= 0.0 || -delta > glue.shrink);
        if overfull && to != from + 1 {
            return None;
        }
        let opportunity = &self.opportunities[to];
        // A word is broken only where it does not fit: the line must be full.
        if opportunity.emergency && !fills_the_line(span.with_next, width) {
            return None;
        }
        // The last line of the paragraph, and a line that a forced break ends, are not
        // justified: they cost nothing if they are short, as in TeX with `\parfillskip`.
        // (Else the line before such a line would be left loose to fill it.)
        let ragged_line =
            (self.is_last(to) || opportunity.forced || opportunity.emergency) && delta >= 0.0;
        // (the emergency stretch takes up slack that no breaking can place; it is added to the
        // stretch of the line, never to its shrink)
        let glue = if delta > 0.0 && self.emergency_stretch > 0.0 {
            GlueTotals {
                stretch: glue.stretch + self.emergency_stretch,
                shrink: glue.shrink,
            }
        } else {
            glue
        };
        let ratio = if ragged_line {
            0.0
        } else {
            adjustment_ratio(delta, glue)
        };
        let badness = if ragged_line {
            0.0
        } else {
            line_badness(ratio)
        };
        // A line above the tolerance is one that cannot be set. The smallest piece that can end a
        // line stays: a word or a box that is wider than the line has a line of its own.
        if badness > self.tolerance && !(overfull && to == from + 1) {
            return None;
        }
        Some(LineCost {
            badness,
            fitness: fitness_class(ratio),
        })
    }

    /// The demerits of a path that a line with `cost` ends at `to`, after the path of
    /// `previous_demerits` that ended in `previous_state`.
    #[inline(always)]
    fn demerits(
        &self,
        to: usize,
        previous_demerits: f64,
        previous_state: usize,
        cost: &LineCost,
    ) -> f64 {
        let opportunity = &self.opportunities[to];
        let (previous_fitness, previous_hyphen) = decode_state(previous_state);
        // like in TeX the penalty of a break counts towards the badness of the line before
        // it is squared: a hyphen is worth a looser line
        let penalty = if opportunity.penalty > 0 && opportunity.penalty < 10_000 {
            f64::from(opportunity.penalty)
        } else {
            0.0
        };
        let mut demerits = previous_demerits + (LINE_PENALTY + cost.badness + penalty).powi(2);
        if opportunity.penalty >= 10_000 {
            demerits += f64::from(opportunity.penalty).powi(2);
        } else if opportunity.penalty < 0 && opportunity.penalty > -10_000 {
            demerits -= f64::from(opportunity.penalty).powi(2);
        }
        if cost.fitness.abs_diff(previous_fitness) > 1 {
            demerits += ADJACENT_FITNESS_DEMERITS;
        }
        if previous_hyphen && opportunity.hyphen {
            demerits += DOUBLE_HYPHEN_DEMERITS;
        }
        if self.is_last(to) && previous_hyphen {
            demerits += opportunity
                .final_hyphen_demerits
                .unwrap_or(FINAL_HYPHEN_DEMERITS);
        }
        demerits
    }
}

/// Whether a path of `demerits` from the break `from` takes the place of the `current` one of a
/// state (its demerits and where its last line starts). Of equal demerits, the line that starts
/// last wins: the lines in front of it are as long as they can be, as in a greedy breaking. (Equal
/// demerits are what lines without glue have, such as the ones of text that is broken anywhere:
/// all of them are as bad as can be, whatever their length.)
fn replaces(demerits: f64, current: Option<(f64, Option<usize>)>, from: usize) -> bool {
    current.map_or(true, |(current_demerits, current_start)| {
        demerits < current_demerits
            || demerits == current_demerits && current_start.is_some_and(|start| from > start)
    })
}

/// Whether the line that ends at `to` and starts at `from` cannot shrink to any of the line
/// widths, the widest of which is `widest`, and is not the smallest piece that can end a line (which
/// can be overfull): then no line that starts before it fits either (see [`break_paragraph`]).
fn too_wide(from: usize, to: usize, natural_width: f64, glue: GlueTotals, widest: f64) -> bool {
    from + 1 < to && natural_width - glue.shrink.max(0.0) > widest
}

/// The widest of the line widths.
fn widest(line_widths: &[f64]) -> f64 {
    line_widths
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max)
}

/// `forced_prefix[i]` is the number of the forced breaks among the first `i` opportunities.
fn fill_forced_prefix(opportunities: &[BreakOpportunity], forced_prefix: &mut Vec<usize>) {
    forced_prefix.clear();
    forced_prefix.push(0);
    for opportunity in opportunities {
        forced_prefix.push(forced_prefix.last().unwrap() + usize::from(opportunity.forced));
    }
}

/// The widths of the lines `0..=shaped` from every start in `0..starts`, line by line.
fn fill_line_widths(
    shaped: usize,
    starts: usize,
    line_width: &mut impl FnMut(usize, usize) -> f64,
    widths: &mut Vec<f64>,
) {
    widths.clear();
    for line in 0..=shaped {
        widths.extend((0..starts).map(|from| line_width(line, from)));
    }
}

fn state_index(fitness: usize, hyphen: bool) -> usize {
    fitness * HYPHEN_STATES + usize::from(hyphen)
}

fn decode_state(state: usize) -> (usize, bool) {
    (state / HYPHEN_STATES, state % HYPHEN_STATES != 0)
}

fn adjustment_ratio(delta: f64, glue: GlueTotals) -> f64 {
    if delta >= 0.0 {
        if delta == 0.0 {
            0.0
        } else if glue.stretch > 0.0 {
            delta / glue.stretch
        } else {
            10.0
        }
    } else if glue.shrink > 0.0 {
        delta / glue.shrink
    } else {
        -10.0
    }
}

fn line_badness(ratio: f64) -> f64 {
    (100.0 * ratio.abs().powi(3)).min(10_000.0)
}

fn fitness_class(ratio: f64) -> usize {
    if ratio < -0.5 {
        0
    } else if ratio <= 0.5 {
        1
    } else if ratio <= 1.0 {
        2
    } else {
        3
    }
}

/// Whether a line is full: one more piece (`with_next`, the width of the line with it) would not
/// fit on it, even shrunk. A line that ends at an emergency break is, because the break is only
/// there for a word that is too wide.
fn fills_the_line(with_next: Option<(f64, GlueTotals)>, width: f64) -> bool {
    with_next.is_none_or(|(natural, glue)| {
        let delta = width - natural;
        delta < 0.0 && (glue.shrink <= 0.0 || -delta > glue.shrink)
    })
}

/// Use the Knuth-Plass paragraph layout algorithm to compute the optimal breakpoints.
///
/// # Discussion
///
/// The problem solved by this function is know in the literature as the "least-weight subsequence
/// problem". Here we employ an algorithm to solve this problem in the context of paragraph layout.
///
/// The input to this function is a paragraph and a list of possible break points. The output of
/// this function is the sequence of break points that lead to the best paragraph layout.
///
/// # Arguments
///
/// - `num_breakpoints` is the total number of possible break points.
/// - `weight` should be a function that for a given pair of break points computes the total
///   demerits of the line between these break points.
///
/// # Returns
///
/// The return value is a list of break points that has the minimum weight.
#[cfg(test)]
pub fn compute_breakpoints(
    num_breakpoints: usize,
    weight: &mut dyn FnMut(usize, usize) -> f64,
) -> Vec<usize> {
    let mut nodes: Vec<Node> = Vec::with_capacity(num_breakpoints);
    let mut active_nodes: Vec<usize> = vec![0];

    nodes.push(Node {
        position: 0,
        weight: 0.0,
        previous: None,
    });

    for i in 1..num_breakpoints {
        let mut j = 0;

        let mut minimal_observed_weight = f64::INFINITY;
        let mut optimal_node = None;

        // TODO: Use drain_filter once it is stable
        while j != active_nodes.len() {
            let node_index = active_nodes[j];
            let node = nodes[node_index];

            let weight_ij = weight(node.position, i);
            let forced_break = weight_ij == f64::NEG_INFINITY;

            // a forced break adds no demerits for the segment before it, but the best way to get
            // to the start of that segment still has to be chosen
            let current_weight = if forced_break {
                node.weight
            } else {
                weight_ij + node.weight
            };
            if current_weight.is_infinite() || forced_break {
                active_nodes.remove(j);
            } else {
                j += 1;
            }

            if current_weight < minimal_observed_weight {
                minimal_observed_weight = current_weight;
                optimal_node = Some(Node {
                    position: i,
                    weight: current_weight,
                    previous: Some(node_index),
                });
            }
        }

        if let Some(best_node) = optimal_node {
            nodes.push(best_node);
            active_nodes.push(nodes.len() - 1);
        }
    }

    // find all the ancestors of the last breakpoint
    let mut node = nodes[active_nodes.last().cloned().unwrap_or(0)];
    let mut result = vec![];
    loop {
        result.push(node.position);
        if let Some(index) = node.previous {
            node = nodes[index];
        } else {
            break;
        }
    }
    result.reverse();
    result
}

/// The breakings of [`break_paragraph`] in the shape that the tests of the crate use, with a
/// workspace of their own (these allocate: they are not for the service).
#[cfg(test)]
pub(crate) mod allocating {
    use super::*;

    /// The breaks of a paragraph, and how every line fits.
    #[derive(Debug, Clone, PartialEq)]
    pub struct ParagraphLines {
        /// The indices of the break opportunities where lines start and end: the first is 0.
        pub breaks: Vec<usize>,
        /// The fitness class of every line: the line that ends at `breaks[i + 1]` has `fitness[i]`.
        pub fitness: Vec<u8>,
        pub demerits: Vec<f64>,
        pub badness: Vec<f64>,
    }

    impl ParagraphLines {
        pub fn lines(&self) -> usize {
            self.breaks.len().saturating_sub(1)
        }

        pub fn total_demerits(&self) -> f64 {
            self.demerits.iter().sum()
        }

        pub(crate) fn of(opportunities: usize, lines: &[BrokenLine]) -> ParagraphLines {
            let breaks = match lines.first() {
                Some(first) => std::iter::once(first.from)
                    .chain(lines.iter().map(|line| line.to))
                    .collect(),
                None if opportunities > 0 => vec![0],
                None => vec![],
            };
            ParagraphLines {
                breaks,
                fitness: lines.iter().map(|line| line.fitness).collect(),
                demerits: lines.iter().map(|line| line.demerits).collect(),
                badness: lines.iter().map(|line| line.badness).collect(),
            }
        }
    }

    pub fn compute_paragraph_breakpoints(
        opportunities: &[BreakOpportunity],
        line_metrics: impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
        line_width: impl FnMut(usize) -> f64,
    ) -> Vec<usize> {
        compute_paragraph_lines(
            opportunities,
            line_metrics,
            line_width,
            LineStart::PARAGRAPH,
            true,
        )
        .breaks
    }

    pub fn compute_paragraph_lines(
        opportunities: &[BreakOpportunity],
        line_metrics: impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
        mut line_width: impl FnMut(usize) -> f64,
        start: LineStart,
        ends_paragraph: bool,
    ) -> ParagraphLines {
        compute_paragraph_lines_shaped(
            opportunities,
            line_metrics,
            |_, from| line_width(from),
            0,
            start,
            ends_paragraph,
        )
    }

    pub fn compute_paragraph_lines_shaped(
        opportunities: &[BreakOpportunity],
        line_metrics: impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
        line_width: impl FnMut(usize, usize) -> f64,
        shaped: usize,
        start: LineStart,
        ends_paragraph: bool,
    ) -> ParagraphLines {
        compute_paragraph_variants_shaped(
            opportunities,
            line_metrics,
            line_width,
            shaped,
            start,
            ends_paragraph,
            0,
        )
        .swap_remove(0)
    }

    pub fn compute_paragraph_variants(
        opportunities: &[BreakOpportunity],
        line_metrics: impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
        mut line_width: impl FnMut(usize) -> f64,
        start: LineStart,
        ends_paragraph: bool,
        extra: u32,
    ) -> Vec<ParagraphLines> {
        compute_paragraph_variants_shaped(
            opportunities,
            line_metrics,
            |_, from| line_width(from),
            0,
            start,
            ends_paragraph,
            extra,
        )
    }

    pub fn compute_paragraph_variants_shaped(
        opportunities: &[BreakOpportunity],
        mut line_metrics: impl FnMut(usize, usize) -> Option<(f64, GlueTotals)>,
        mut line_width: impl FnMut(usize, usize) -> f64,
        shaped: usize,
        start: LineStart,
        ends_paragraph: bool,
        extra: u32,
    ) -> Vec<ParagraphLines> {
        let mut workspace = SearchWorkspace::new();
        while let Err(full) = break_paragraph(
            opportunities,
            &mut line_metrics,
            &mut line_width,
            shaped,
            start,
            ends_paragraph,
            extra,
            LineQuality::LeastDemerits,
            &mut workspace,
        ) {
            workspace.reserve(&full);
        }
        workspace
            .breakings()
            .iter()
            .map(|lines| ParagraphLines::of(opportunities.len(), lines))
            .collect()
    }
}

#[cfg(test)]
mod test {
    use super::allocating::*;
    use super::*;

    /// Calculates the demerits for a line between the breakpoints `from` and `to`.
    fn line_demerits(from: usize, to: usize, offsets: &[f64], line_width: f64) -> f64 {
        let natural_width = offsets[to] - offsets[from];
        (natural_width - line_width).powi(2)
    }

    /// Words of equal width (10) with a space between: a line of width 40 holds 3 words.
    fn uniform_words(count: usize) -> (Vec<BreakOpportunity>, Vec<f64>) {
        let opportunities = vec![BreakOpportunity::default(); count + 1];
        let advance = (0..=count).map(|index| index as f64 * 10.0).collect();
        (opportunities, advance)
    }

    #[test]
    fn the_first_lines_can_have_a_width_of_their_own() {
        let (opportunities, advance) = uniform_words(12);
        let metrics = |from: usize, to: usize| {
            Some((
                advance[to] - advance[from],
                GlueTotals {
                    stretch: 0.0,
                    shrink: 0.0,
                },
            ))
        };
        // two lines of 2 words, then lines of 4 words
        let widths = |line: usize, _from: usize| if line < 2 { 20.0 } else { 40.0 };
        let lines = compute_paragraph_lines_shaped(
            &opportunities,
            metrics,
            widths,
            2,
            LineStart::PARAGRAPH,
            true,
        );
        assert_eq!(lines.breaks, vec![0, 2, 4, 8, 12]);
        // (without a shape the lines are the ones of the width after it)
        let plain = compute_paragraph_lines_shaped(
            &opportunities,
            metrics,
            |_, _| 40.0,
            0,
            LineStart::PARAGRAPH,
            true,
        );
        assert_eq!(plain.breaks, vec![0, 4, 8, 12]);
        // (and the lines that count their number agree)
        let variants = compute_paragraph_variants_shaped(
            &opportunities,
            metrics,
            widths,
            2,
            LineStart::PARAGRAPH,
            true,
            1,
        );
        assert_eq!(variants[0].breaks, lines.breaks);
    }

    #[test]
    fn test_1() {
        let mut widths = vec![];
        for i in 1..=12 {
            match i % 2 {
                0 => widths.push(4.0),
                _ => widths.push(3.0),
            }
        }
        let mut offsets: Vec<_> = widths
            .into_iter()
            .scan(0.0, |a, b| {
                *a += b;
                Some(*a)
            })
            .collect();
        offsets.insert(0, 0.0);

        let sequence = compute_breakpoints(offsets.len(), &mut |from, to| {
            line_demerits(from, to, &offsets, 15.0)
        });

        println!("{:?}", sequence);
    }

    /// A paragraph for the tests of the start of the breaking: the widths of the words, which
    /// opportunities are hyphens, and the width of the lines. The spaces stretch and shrink.
    struct Paragraph {
        opportunities: Vec<BreakOpportunity>,
        advance: Vec<f64>,
        width: f64,
    }

    impl Paragraph {
        fn metrics(&self, from: usize, to: usize) -> Option<(f64, GlueTotals)> {
            let spaces = (to - from - 1) as f64;
            Some((
                self.advance[to] - self.advance[from],
                GlueTotals {
                    stretch: 1.5 * spaces + 1.0,
                    shrink: 0.5 * spaces,
                },
            ))
        }

        fn lines(&self, start: LineStart) -> ParagraphLines {
            self.lines_of(start, true)
        }

        fn lines_of(&self, start: LineStart, ends_paragraph: bool) -> ParagraphLines {
            compute_paragraph_lines(
                &self.opportunities,
                |from, to| self.metrics(from, to),
                |_| self.width,
                start,
                ends_paragraph,
            )
        }

        /// The demerits of a sequence of breaks, as the breaker counts them, or `None` if the
        /// breaker does not allow it.
        fn demerits(&self, breaks: &[usize], start: LineStart) -> Option<(f64, Vec<u8>)> {
            self.demerits_of(breaks, start, true)
        }

        fn demerits_of(
            &self,
            breaks: &[usize],
            start: LineStart,
            ends_paragraph: bool,
        ) -> Option<(f64, Vec<u8>)> {
            let last = self.opportunities.len() - 1;
            let (mut fitness, mut hyphen) = (usize::from(start.fitness), start.hyphen);
            let mut total = 0.0;
            let mut classes = vec![];
            for window in breaks.windows(2) {
                let (from, to) = (window[0], window[1]);
                if self.opportunities[from + 1..to]
                    .iter()
                    .any(|opportunity| opportunity.forced)
                {
                    return None;
                }
                let (natural, glue) = self.metrics(from, to)?;
                let delta = self.width - natural;
                let overfull = delta < 0.0 && (glue.shrink <= 0.0 || -delta > glue.shrink);
                if overfull && to != from + 1 {
                    return None;
                }
                let ragged_line =
                    (ends_paragraph && to == last || self.opportunities[to].forced) && delta >= 0.0;
                let ratio = if ragged_line {
                    0.0
                } else {
                    adjustment_ratio(delta, glue)
                };
                let badness = if ragged_line {
                    0.0
                } else {
                    line_badness(ratio)
                };
                let class = fitness_class(ratio);
                let opportunity = self.opportunities[to];
                let penalty = if opportunity.penalty > 0 && opportunity.penalty < 10_000 {
                    f64::from(opportunity.penalty)
                } else {
                    0.0
                };
                total += (LINE_PENALTY + badness + penalty).powi(2);
                if opportunity.penalty >= 10_000 {
                    total += f64::from(opportunity.penalty).powi(2);
                } else if opportunity.penalty < 0 && opportunity.penalty > -10_000 {
                    total -= f64::from(opportunity.penalty).powi(2);
                }
                if class.abs_diff(fitness) > 1 {
                    total += ADJACENT_FITNESS_DEMERITS;
                }
                if hyphen && opportunity.hyphen {
                    total += DOUBLE_HYPHEN_DEMERITS;
                }
                if ends_paragraph && to == last && hyphen {
                    total += opportunity
                        .final_hyphen_demerits
                        .unwrap_or(FINAL_HYPHEN_DEMERITS);
                }
                fitness = class;
                hyphen = opportunity.hyphen;
                classes.push(class as u8);
            }
            Some((total, classes))
        }

        /// The badness of every line of a sequence of breaks that the breaker allows.
        fn badness_of(&self, breaks: &[usize], ends_paragraph: bool) -> Vec<f64> {
            let last = self.opportunities.len() - 1;
            breaks
                .windows(2)
                .map(|window| {
                    let (natural, glue) = self.metrics(window[0], window[1]).unwrap();
                    let delta = self.width - natural;
                    if (ends_paragraph && window[1] == last || self.opportunities[window[1]].forced)
                        && delta >= 0.0
                    {
                        0.0
                    } else {
                        line_badness(adjustment_ratio(delta, glue))
                    }
                })
                .collect()
        }

        /// The lines of a breaking in a quality, as the breaker makes them (see
        /// [`LineQuality`](crate::paragraph::LineQuality)).
        fn lines_in_quality(
            &self,
            start: LineStart,
            quality: LineQuality,
        ) -> super::allocating::ParagraphLines {
            let mut workspace = SearchWorkspace::new();
            let mut metrics = |from: usize, to: usize| self.metrics(from, to);
            let mut width = |_: usize, _: usize| self.width;
            loop {
                match break_paragraph(
                    &self.opportunities,
                    &mut metrics,
                    &mut width,
                    0,
                    start,
                    true,
                    0,
                    quality,
                    &mut workspace,
                ) {
                    Ok(()) => break,
                    Err(full) => workspace.reserve(&full),
                }
            }
            ParagraphLines::of(self.opportunities.len(), workspace.breakings().get(0))
        }

        /// The least demerits of all the ways to break the paragraph.
        fn least_demerits(&self, start: LineStart) -> Option<f64> {
            self.least_demerits_of(start, true)
        }

        fn least_demerits_of(&self, start: LineStart, ends_paragraph: bool) -> Option<f64> {
            let last = self.opportunities.len() - 1;
            let inner = last - 1;
            (0u32..1 << inner)
                .filter_map(|mask| {
                    let mut breaks = vec![0];
                    breaks.extend((1..=inner).filter(|&bit| mask & (1 << (bit - 1)) != 0));
                    breaks.push(last);
                    self.demerits_of(&breaks, start, ends_paragraph)
                        .map(|(total, _)| total)
                })
                .min_by(f64::total_cmp)
        }
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, below: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % below
        }
    }

    fn random_paragraph(random: &mut Random) -> Paragraph {
        let words = 6 + random.below(6) as usize;
        let mut advance = vec![0.0];
        for _ in 0..words {
            advance.push(advance.last().unwrap() + 2.0 + random.below(8) as f64);
        }
        let opportunities = (0..=words)
            .map(|index| {
                let hyphen = index != 0 && index != words && random.below(4) == 0;
                BreakOpportunity {
                    forced: false,
                    hyphen,
                    penalty: if hyphen { 50 } else { 0 },
                    ..Default::default()
                }
            })
            .collect();
        Paragraph {
            opportunities,
            advance,
            width: 14.0 + random.below(14) as f64,
        }
    }

    const STARTS: [LineStart; 8] = {
        let mut starts = [LineStart::PARAGRAPH; 8];
        let mut index = 0;
        while index < 8 {
            starts[index] = LineStart {
                fitness: (index / 2) as u8,
                hyphen: index % 2 == 1,
            };
            index += 1;
        }
        starts
    };

    #[test]
    fn a_settable_breaking_has_no_line_that_cannot_be_set() {
        // a paragraph whose breaking of the least demerits ends a line that cannot be set is broken
        // again where no line is above the tolerance, where such a breaking exists
        let mut random = Random(0x2545_F491_4F6C_DD1D);
        let mut examined = 0;
        for _ in 0..600 {
            let paragraph = random_paragraph(&mut random);
            for start in STARTS {
                let least = paragraph.lines_in_quality(start, LineQuality::LeastDemerits);
                let settable = paragraph.lines_in_quality(start, LineQuality::Settable);
                if least.badness.iter().all(|badness| *badness < INF_BADNESS) {
                    // nothing to repair: the two are the same breaking
                    assert_eq!(least, settable, "{start:?}");
                    continue;
                }
                examined += 1;
                let last = paragraph.opportunities.len() - 1;
                let has_feasible = (0u32..1 << (last - 1)).any(|mask| {
                    let mut breaks = vec![0];
                    breaks.extend((1..=last - 1).filter(|&bit| mask & (1 << (bit - 1)) != 0));
                    breaks.push(last);
                    paragraph
                        .badness_of(&breaks, true)
                        .iter()
                        .all(|badness| *badness < INF_BADNESS)
                });
                if has_feasible {
                    assert!(
                        settable
                            .badness
                            .iter()
                            .all(|badness| *badness < INF_BADNESS),
                        "{start:?}: {:?} has an unsettable line",
                        settable.breaks
                    );
                }
            }
        }
        assert!(
            examined > 0,
            "no paragraph with an unsettable line was examined"
        );
    }

    #[test]
    fn the_breaks_of_every_start_have_the_least_demerits_of_all_breaks() {
        let mut random = Random(0x9E37_79B9_7F4A_7C15);
        let mut differing = 0;
        let mut checked = 0;
        for _ in 0..400 {
            let paragraph = random_paragraph(&mut random);
            let mut previous: Option<Vec<usize>> = None;
            for start in STARTS {
                let found = paragraph.lines(start);
                let Some(least) = paragraph.least_demerits(start) else {
                    continue;
                };
                let (demerits, classes) = paragraph
                    .demerits(&found.breaks, start)
                    .expect("the breaker finds breaks that it allows");
                assert!(
                    (demerits - least).abs() < 1e-6,
                    "{start:?}: the breaks {:?} have {demerits} demerits, the least is {least}",
                    found.breaks
                );
                // the fitness of every line is that of the line as the breaker counted it
                assert_eq!(found.fitness, classes, "{start:?} {:?}", found.breaks);
                if previous
                    .as_ref()
                    .is_some_and(|breaks| *breaks != found.breaks)
                {
                    differing += 1;
                }
                previous = Some(found.breaks);
                checked += 1;
            }
        }
        assert!(checked > 1000, "{checked} paragraphs checked");
        // the line in front can change the breaks: the test is only worth something if it does
        assert!(
            differing > 20,
            "{differing} paragraphs break differently after another line"
        );
    }

    #[test]
    fn the_part_of_a_paragraph_that_ends_at_a_cut_has_the_least_demerits_of_all_breaks() {
        // the last line of a part that ends at a cut is a line like the others: it is not ragged
        // and it is not counted as the last line of a paragraph
        let mut random = Random(0x0DDB_1A5E_5BAD_5EED);
        let (mut checked, mut differing) = (0, 0);
        for _ in 0..400 {
            let paragraph = random_paragraph(&mut random);
            for start in STARTS {
                let Some(least) = paragraph.least_demerits_of(start, false) else {
                    continue;
                };
                let part = paragraph.lines_of(start, false);
                let (demerits, classes) = paragraph
                    .demerits_of(&part.breaks, start, false)
                    .expect("the breaker finds breaks that it allows");
                assert!(
                    (demerits - least).abs() < 1e-6,
                    "{start:?}: the breaks {:?} have {demerits} demerits, the least is {least}",
                    part.breaks
                );
                assert_eq!(part.fitness, classes);
                // the part ends where the paragraph is cut
                assert_eq!(
                    part.breaks.last(),
                    Some(&(paragraph.opportunities.len() - 1))
                );
                if part.breaks != paragraph.lines_of(start, true).breaks {
                    differing += 1;
                }
                checked += 1;
            }
        }
        assert!(checked > 1000, "{checked} parts checked");
        assert!(
            differing > 20,
            "{differing} parts break differently from a whole paragraph"
        );
    }

    #[test]
    fn the_variants_have_the_least_demerits_for_every_number_of_lines_around_the_optimum() {
        use std::collections::BTreeMap;
        let mut random = Random(0xFEED_FACE_CAFE_BEEF);
        let (mut checked, mut others) = (0, 0);
        for round in 0..200 {
            let mut paragraph = random_paragraph(&mut random);
            // some of the paragraphs have a forced break, which needs lines of its own
            if round % 3 == 0 {
                let middle = paragraph.opportunities.len() / 2;
                paragraph.opportunities[middle].forced = true;
            }
            let last = paragraph.opportunities.len() - 1;
            for start in STARTS {
                for ends_paragraph in [true, false] {
                    // the least demerits of all breakings, by their number of lines
                    let mut least: BTreeMap<usize, f64> = BTreeMap::new();
                    for mask in 0u32..1 << (last - 1) {
                        let mut breaks = vec![0];
                        breaks.extend((1..last).filter(|&bit| mask & (1 << (bit - 1)) != 0));
                        breaks.push(last);
                        if let Some((demerits, _)) =
                            paragraph.demerits_of(&breaks, start, ends_paragraph)
                        {
                            let entry = least.entry(breaks.len() - 1).or_insert(f64::INFINITY);
                            *entry = entry.min(demerits);
                        }
                    }
                    if least.is_empty() {
                        continue;
                    }
                    for extra in [0, 1, 2] {
                        let variants = compute_paragraph_variants(
                            &paragraph.opportunities,
                            |from, to| paragraph.metrics(from, to),
                            |_| paragraph.width,
                            start,
                            ends_paragraph,
                            extra,
                        );
                        let optimum = compute_paragraph_lines(
                            &paragraph.opportunities,
                            |from, to| paragraph.metrics(from, to),
                            |_| paragraph.width,
                            start,
                            ends_paragraph,
                        );
                        // the first is the optimum
                        assert_eq!(variants[0], optimum);
                        let around = variants[0].lines();
                        // there is one for every number of lines in the band that a breaking has
                        let expected: Vec<usize> = least
                            .keys()
                            .copied()
                            .filter(|&lines| {
                                lines != around && lines.abs_diff(around) <= extra as usize
                            })
                            .collect();
                        let found: Vec<usize> =
                            variants[1..].iter().map(ParagraphLines::lines).collect();
                        assert_eq!(
                            found, expected,
                            "{start:?} {ends_paragraph} extra {extra} around {around}"
                        );
                        for variant in &variants {
                            let lines = variant.lines();
                            let (total, classes) = paragraph
                                .demerits_of(&variant.breaks, start, ends_paragraph)
                                .expect("the breaker finds breaks that it allows");
                            assert!(
                                (total - least[&lines]).abs() < 1e-6,
                                "{lines} lines: {total} demerits, the least is {}",
                                least[&lines]
                            );
                            assert_eq!(variant.fitness, classes);
                            assert_eq!(variant.badness.len(), variant.lines());
                            assert_eq!(
                                variant.badness,
                                paragraph.badness_of(&variant.breaks, ends_paragraph)
                            );
                            assert!((variant.total_demerits() - total).abs() < 1e-6);
                            // the demerits of every line are what it adds to the lines in front
                            let mut before = 0.0;
                            for (line, demerits) in variant.demerits.iter().enumerate() {
                                let (so_far, _) = paragraph
                                    .demerits_of(&variant.breaks[..line + 2], start, ends_paragraph)
                                    .unwrap();
                                assert!(
                                    (so_far - before - demerits).abs() < 1e-6,
                                    "line {line} of {lines}"
                                );
                                before = so_far;
                            }
                            checked += 1;
                        }
                        others += variants.len() - 1;
                    }
                }
            }
        }
        assert!(checked > 2000, "{checked} breakings checked");
        assert!(
            others > 500,
            "{others} breakings with another number of lines"
        );
    }

    #[test]
    fn the_demerits_of_the_lines_of_a_breaking_are_those_of_the_lines() {
        let mut random = Random(0x1357_9BDF_2468_ACE0);
        for _ in 0..100 {
            let paragraph = random_paragraph(&mut random);
            for start in STARTS {
                let found = paragraph.lines(start);
                if found.demerits.iter().any(|d| d.is_infinite()) {
                    continue;
                }
                let (total, _) = paragraph.demerits(&found.breaks, start).unwrap();
                assert!((found.total_demerits() - total).abs() < 1e-6);
                assert_eq!(found.demerits.len(), found.lines());
            }
        }
    }

    #[test]
    fn a_hyphen_in_front_keeps_the_first_line_from_ending_in_one() {
        // two hyphens in a row cost the demerits of a double hyphen, so there are paragraphs whose
        // first line ends in a hyphen if it follows nothing, and does not if it follows a hyphen
        let mut random = Random(0x1234_5678_9ABC_DEF1);
        let hyphen_start = LineStart {
            fitness: LineStart::DECENT,
            hyphen: true,
        };
        let (mut avoided, mut never_added) = (0, true);
        for _ in 0..400 {
            let paragraph = random_paragraph(&mut random);
            let ends_in_hyphen = |breaks: &[usize]| paragraph.opportunities[breaks[1]].hyphen;
            let plain = paragraph.lines(LineStart::PARAGRAPH).breaks;
            let after = paragraph.lines(hyphen_start).breaks;
            if ends_in_hyphen(&plain) && !ends_in_hyphen(&after) {
                avoided += 1;
            }
            // a hyphen in front never makes a hyphen at the end of the first line the choice if
            // it was not one without
            if !ends_in_hyphen(&plain) && ends_in_hyphen(&after) {
                never_added = false;
            }
        }
        assert!(
            avoided > 0,
            "no paragraph was found where a hyphen in front changes the first line"
        );
        assert!(never_added);
    }

    fn pieces(widths: &[f64], forced: &[usize]) -> (Vec<BreakOpportunity>, Vec<f64>) {
        // widths of the words, with an opportunity in front of each, one at the end
        let mut advance = vec![0.0];
        for w in widths {
            advance.push(advance.last().unwrap() + w);
        }
        let opportunities = (0..=widths.len())
            .map(|i| BreakOpportunity {
                forced: forced.contains(&i),
                hyphen: false,
                penalty: 0,
                ..Default::default()
            })
            .collect();
        (opportunities, advance)
    }

    /// Rigid spaces with a finite stretch at the end of every line, as for ragged text.
    fn ragged(opportunities: &[BreakOpportunity], advance: &[f64], width: f64) -> Vec<usize> {
        compute_paragraph_breakpoints(
            opportunities,
            |from, to| {
                Some((
                    advance[to] - advance[from],
                    GlueTotals {
                        stretch: 8.0,
                        shrink: 0.0,
                    },
                ))
            },
            |_| width,
        )
    }

    #[test]
    fn ragged_lines_never_exceed_the_width() {
        let (opportunities, advance) = pieces(&[4.0; 9], &[]);
        let sequence = ragged(&opportunities, &advance, 10.0);
        for window in sequence.windows(2) {
            assert!(
                advance[window[1]] - advance[window[0]] <= 10.0,
                "{sequence:?}"
            );
        }
    }

    #[test]
    fn ragged_overfull_word_gets_its_own_line() {
        let (opportunities, advance) = pieces(&[4.0, 4.0, 12.0, 4.0], &[]);
        let sequence = ragged(&opportunities, &advance, 10.0);
        assert_eq!(sequence, [0, 2, 3, 4]);
    }

    #[test]
    fn ragged_breaking_respects_mandatory_breaks() {
        let (opportunities, advance) = pieces(&[4.0, 4.0, 4.0, 4.0], &[1]);
        let sequence = ragged(&opportunities, &advance, 10.0);
        assert_eq!(sequence[..2], [0, 1]);
    }

    #[test]
    fn glue_stretch_and_shrink_set_the_adjustment_ratio() {
        let glue = GlueTotals {
            stretch: 4.0,
            shrink: 2.0,
        };

        assert_eq!(adjustment_ratio(2.0, glue), 0.5);
        assert_eq!(adjustment_ratio(-1.0, glue), -0.5);
        assert_eq!(line_badness(0.5), 12.5);
        assert_eq!(line_badness(10.0), 10_000.0);
    }

    #[test]
    fn breakpoint_penalty_prefers_an_equivalent_non_hyphen_break() {
        let opportunities = [
            BreakOpportunity {
                forced: false,
                hyphen: false,
                penalty: 0,
                ..Default::default()
            },
            BreakOpportunity {
                forced: false,
                hyphen: true,
                penalty: 50,
                ..Default::default()
            },
            BreakOpportunity {
                forced: false,
                hyphen: false,
                penalty: 0,
                ..Default::default()
            },
            BreakOpportunity {
                forced: false,
                hyphen: false,
                penalty: 0,
                ..Default::default()
            },
        ];
        let sequence = compute_paragraph_breakpoints(
            &opportunities,
            |from, to| match (from, to) {
                (0, 3) | (1, 2) => None,
                _ => Some((10.0, GlueTotals::default())),
            },
            |_| 10.0,
        );

        assert_eq!(sequence, vec![0, 2, 3]);
    }

    #[test]
    fn the_penalty_of_a_hyphen_is_added_to_the_badness_of_its_line() {
        // Without the hyphen the first line is a bit loose (badness 45); with the hyphen it is
        // perfect. As in TeX the hyphen penalty (50) is added to the badness before the sum is
        // squared, which makes the loose line the cheaper one. Added after squaring it would
        // be cheaper to hyphenate.
        let opportunities = [
            BreakOpportunity {
                forced: false,
                hyphen: false,
                penalty: 0,
                ..Default::default()
            },
            BreakOpportunity {
                forced: false,
                hyphen: true,
                penalty: 50,
                ..Default::default()
            },
            BreakOpportunity {
                forced: false,
                hyphen: false,
                penalty: 0,
                ..Default::default()
            },
            BreakOpportunity {
                forced: false,
                hyphen: false,
                penalty: 0,
                ..Default::default()
            },
        ];
        let sequence = compute_paragraph_breakpoints(
            &opportunities,
            |from, to| match (from, to) {
                (0, 1) | (1, 3) => Some((10.0, GlueTotals::default())),
                (0, 2) => Some((
                    2.34,
                    GlueTotals {
                        stretch: 10.0,
                        shrink: 0.0,
                    },
                )),
                (2, 3) => Some((5.0, GlueTotals::default())),
                _ => None,
            },
            |_| 10.0,
        );

        assert_eq!(sequence, vec![0, 2, 3]);
    }
    /// A paragraph of `ab ` (width 4) and then a word of `letters` letters of width 3, whose
    /// breaks are emergency breaks.
    fn with_a_long_word(letters: usize, width: f64) -> Vec<usize> {
        let mut widths = vec![4.0];
        widths.extend(std::iter::repeat_n(3.0, letters));
        let (mut opportunities, advance) = pieces(&widths, &[]);
        // the opportunities inside of the word (not the one in front of it, nor the last)
        for opportunity in &mut opportunities[2..letters + 1] {
            opportunity.emergency = true;
        }
        ragged_lines(&opportunities, &advance, width)
    }

    fn ragged_lines(opportunities: &[BreakOpportunity], advance: &[f64], width: f64) -> Vec<usize> {
        ragged(opportunities, advance, width)
    }

    #[test]
    fn a_word_that_is_too_wide_for_a_line_is_broken_at_the_end_of_its_lines() {
        // Width 10: three letters fit on a line. The word moves to a line of its own first (it
        // is not started on the line of `ab `), and is then broken where the lines are full.
        assert_eq!(with_a_long_word(8, 10.0), [0, 1, 4, 7, 9]);
    }

    #[test]
    fn a_word_that_fits_on_a_line_is_not_broken() {
        // three letters (9) fit on the line of their own: no emergency break is used, though
        // `ab ` would leave room for one letter on its line
        assert_eq!(with_a_long_word(3, 10.0), [0, 1, 4]);
    }

    #[test]
    fn the_pieces_of_a_broken_word_are_not_stretched() {
        // the lines of a long word have no spaces: they do not cost badness (as a justified line
        // without any glue would)
        let (mut opportunities, advance) = pieces(&[3.0; 7], &[]);
        for opportunity in &mut opportunities[1..6] {
            opportunity.emergency = true;
        }
        let sequence = justified_with_emergency(&opportunities, &advance, 10.0);
        assert_eq!(sequence, [0, 3, 6, 7]);
    }

    #[test]
    fn of_equal_demerits_the_lines_in_front_are_as_long_as_they_can_be() {
        // 10 | 5 | 4 | 3 and 10 | 4 | 5 | 3 have the same lines, and so the same demerits, and only
        // the first is a greedy breaking (as the one of a browser, for text broken anywhere).
        let mut widths = vec![10.0];
        widths.extend([1.0; 9]);
        widths.push(3.0);
        let (opportunities, advance) = pieces(&widths, &[]);
        assert_eq!(ragged(&opportunities, &advance, 5.0), [0, 1, 6, 10, 11]);
    }

    fn justified_with_emergency(
        opportunities: &[BreakOpportunity],
        advance: &[f64],
        width: f64,
    ) -> Vec<usize> {
        compute_paragraph_breakpoints(
            opportunities,
            |from, to| {
                Some((
                    advance[to] - advance[from],
                    GlueTotals {
                        stretch: 0.0,
                        shrink: 0.0,
                    },
                ))
            },
            |_| width,
        )
    }

    /// Justified lines of pieces that are a word and the space behind it, with glue in the spaces.
    fn justified(widths: &[f64], forced: &[usize], width: f64) -> Vec<usize> {
        let (opportunities, advance) = pieces(widths, forced);
        compute_paragraph_breakpoints(
            &opportunities,
            |from, to| {
                let spaces = (to - from).saturating_sub(1) as f64;
                Some((
                    advance[to] - advance[from],
                    GlueTotals {
                        stretch: 2.0 * spaces,
                        shrink: spaces,
                    },
                ))
            },
            |_| width,
        )
    }

    #[test]
    fn a_forced_break_does_not_pull_words_off_the_line_before_it() {
        // Width 25. Without the forced break at 7 the first line is `9 6 5` (20) or `9 6 5 4`
        // (24); the line that the break ends, `4 5 9 6` (24), would be filled to the brim and
        // leave the first line with a stretch of 5, though the 4 fits on it. A line that a
        // forced break ends is not justified, so the 4 stays on the first line.
        let widths = [9.0, 6.0, 5.0, 4.0, 5.0, 9.0, 6.0, 6.0, 7.0];
        assert_eq!(justified(&widths, &[7], 25.0), [0, 4, 7, 9]);
    }

    /// A line that ends in a forced break is not justified, so it costs nothing to leave it short:
    /// the line before it must not be left loose while the first word of the forced line would
    /// still fit on it.
    #[test]
    fn a_line_before_a_forced_break_does_not_make_the_previous_line_loose() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let (mut checked, mut moved) = (0, Vec::new());
        for case in 0..2000 {
            let count = 6 + random(14) as usize;
            // every piece is a word and the space behind it (so it has one unit of glue)
            let widths: Vec<f64> = (0..count).map(|_| (3 + random(7)) as f64).collect();
            let forced_at = 2 + random(count as u64 - 3) as usize;
            let (opportunities, advance) = pieces(&widths, &[forced_at]);
            let width = (14 + random(16)) as f64;
            let sequence = compute_paragraph_breakpoints(
                &opportunities,
                |from, to| {
                    let spaces = (to - from).saturating_sub(1) as f64;
                    Some((
                        advance[to] - advance[from],
                        GlueTotals {
                            stretch: 2.0 * spaces,
                            shrink: spaces,
                        },
                    ))
                },
                |_| width,
            );
            for lines in sequence.windows(3) {
                let (before, from, to) = (lines[0], lines[1], lines[2]);
                // a line that ends at a forced break, behind a line that ends at a soft one
                if !opportunities[to].forced || opportunities[from].forced || to == from + 1 {
                    continue;
                }
                checked += 1;
                let natural = advance[from + 1] - advance[before];
                let slack = width - (advance[from] - advance[before]);
                if natural <= width && slack > 0.0 {
                    moved.push((case, widths.clone(), forced_at, width, sequence.clone()));
                }
            }
        }
        assert!(
            checked > 200,
            "too few paragraphs had such a line ({checked})"
        );
        assert!(
            moved.is_empty(),
            "{} of {checked}: a word of a line that ends in a forced break would fit on the line before it, which is not full; first: {:?}",
            moved.len(),
            moved.first()
        );
    }
}
