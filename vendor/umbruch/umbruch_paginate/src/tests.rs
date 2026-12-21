use crate::paragraph::compute_breakpoints;
use crate::*;
use std::collections::HashMap;

const ALLOWED: BreakKind = BreakKind::Allowed;

fn page(block_size: f32) -> PageTable {
    PageTable::uniform(PageSpec {
        inline_size: 300.0,
        block_size,
    })
}

const START: Position = Position::Item(0);

fn cut(item: usize, line: u32) -> Position {
    Position::InParagraph {
        item,
        cut: Cut(line),
    }
}

/// The fills of the page that starts at the position `at`.
fn fills(flow: GalleyFlow, block_size: f32, at: Position) -> Vec<PageFill> {
    let (problem, mut service) = flow.finish(page(block_size));
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = PageStart {
        at: kernel.intern(at),
        index: usize::from(at != START),
        carry: FloatList::NONE,
    };
    kernel.candidates(&start).to_vec()
}

fn used(fills: &[PageFill]) -> Vec<f32> {
    fills.iter().map(|fill| fill.used).collect()
}

#[test]
fn gaps_at_the_edges_of_a_page_are_discarded() {
    let mut flow = GalleyFlow::new();
    flow.content(10.0).gap(5.0).content(10.0).break_(ALLOWED);
    flow.gap(5.0).content(10.0).gap(7.0);
    // the gap in the middle of the page stays, the one in front of the break goes
    assert_eq!(used(&fills(flow.clone(), 100.0, START)), [25.0, 40.0]);
    // the gaps at the start and at the end of the second page go
    assert_eq!(used(&fills(flow, 100.0, Position::Item(4))), [10.0]);
}

#[test]
fn a_gap_in_front_of_a_break_does_not_count_against_the_page() {
    let mut flow = GalleyFlow::new();
    flow.content(20.0).gap(5.0).break_(ALLOWED).content(20.0);
    let fills = fills(flow, 20.0, START);
    // the second box does not fit, and the end of the document is behind it
    assert_eq!(used(&fills), [20.0]);
    assert!(!fills[0].overflow);
}

#[test]
fn gaps_after_a_forced_break_and_at_the_document_start_are_kept() {
    let mut flow = GalleyFlow::new();
    flow.gap(3.0)
        .content(10.0)
        .break_(BreakKind::Forced)
        .gap(5.0)
        .content(10.0);
    assert_eq!(used(&fills(flow.clone(), 100.0, START)), [13.0]);
    assert_eq!(used(&fills(flow, 100.0, Position::Item(3))), [15.0]);
}

#[test]
fn a_gap_after_a_break_that_is_not_forced_is_discarded_even_if_it_follows_an_avoid() {
    let mut flow = GalleyFlow::new();
    flow.content(10.0)
        .break_(BreakKind::Avoid)
        .gap(5.0)
        .content(10.0);
    assert_eq!(used(&fills(flow, 100.0, Position::Item(2))), [10.0]);
}

fn paragraph(lines: usize, orphans: u32, widows: u32) -> GalleyFlow {
    let mut flow = GalleyFlow::new();
    flow.paragraph(&vec![10.0; lines], orphans, widows, false);
    flow
}

#[test]
fn orphans_are_counted_on_the_page_that_ends_in_the_paragraph() {
    // a paragraph of five lines, cut after 1, 2, 3 and 4 lines, and its end
    let fills = fills(paragraph(5, 2, 2), 100.0, START);
    assert_eq!(used(&fills), [10.0, 20.0, 30.0, 40.0, 50.0]);
    let orphans: Vec<_> = fills.iter().map(|fill| fill.orphan_violation).collect();
    assert_eq!(orphans, [true, false, false, false, false]);
    // the start of the paragraph is not a cut: no widow can be left behind
    assert!(fills.iter().all(|fill| !fill.widow_violation));
}

#[test]
fn widows_are_counted_on_the_page_that_starts_in_the_paragraph() {
    // the page that starts in front of the fourth line has two lines of the paragraph left
    let at_3 = fills(paragraph(5, 2, 2), 100.0, cut(0, 3));
    assert_eq!(used(&at_3), [10.0, 20.0]);
    // the fifth line alone ends the paragraph: it is a widow, and the page that ends in front
    // of it has the right number of lines
    let at_4 = fills(paragraph(5, 2, 2), 100.0, cut(0, 4));
    assert!(at_4[0].widow_violation);
    assert!(!at_3[1].widow_violation);
    // a page that starts at the third cut and ends at the next one has one line of the paragraph
    assert!(at_3[0].orphan_violation);
    assert!(at_3[0].widow_violation);
}

#[test]
fn orphans_and_widows_of_other_paragraphs_do_not_interact() {
    let mut flow = GalleyFlow::new();
    flow.paragraph(&[10.0; 5], 2, 2, false).break_(ALLOWED);
    flow.paragraph(&[10.0; 5], 2, 2, false);
    // the first page that starts in front of the second paragraph and ends after its first
    // line is an orphan; the first paragraph, which ends the page before, plays no role
    let (problem, mut service) = flow.finish(page(100.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    // the page that starts in front of the second paragraph (item 2)
    let at = kernel.intern(Position::Item(2));
    let fills = kernel
        .candidates(&PageStart {
            at,
            index: 1,
            carry: FloatList::NONE,
        })
        .to_vec();
    assert_eq!(fills.len(), 5);
    assert!(fills[0].orphan_violation);
    assert!(!fills[1].orphan_violation && !fills[1].widow_violation);
    // from the fourth cut of the first paragraph: the lines on this page are the last one
    let at = kernel.intern(cut(0, 4));
    let fills = kernel
        .candidates(&PageStart {
            at,
            index: 1,
            carry: FloatList::NONE,
        })
        .to_vec();
    assert!(fills[0].widow_violation);
    assert!(!fills[0].orphan_violation);
}

#[test]
fn cuts_in_a_paragraph_that_avoids_breaks_inside_are_avoid_breaks() {
    let mut flow = GalleyFlow::new();
    flow.paragraph(&[10.0; 3], 1, 1, true);
    let kinds: Vec<_> = fills(flow, 100.0, START)
        .iter()
        .map(|fill| fill.end_kind)
        .collect();
    assert_eq!(kinds, [BreakKind::Avoid, BreakKind::Avoid, ALLOWED]);
}

#[test]
fn an_unbreakable_item_taller_than_the_page_gets_a_page_of_its_own() {
    let mut flow = GalleyFlow::new();
    flow.content(50.0)
        .break_(ALLOWED)
        .content(150.0)
        .break_(ALLOWED)
        .content(50.0);
    let first = fills(flow.clone(), 100.0, START);
    // the second item does not fit: the page stops at the first break
    assert_eq!(used(&first), [50.0]);
    let second = fills(flow.clone(), 100.0, Position::Item(2));
    assert_eq!(used(&second), [150.0]);
    assert!(second[0].overflow);
    // the page after it is a normal page
    let third = fills(flow, 100.0, Position::Item(4));
    assert_eq!(used(&third), [50.0]);
    assert!(!third[0].overflow);
}

#[test]
fn an_overflowing_end_of_the_document_is_listed_when_nothing_else_is() {
    let mut flow = GalleyFlow::new();
    flow.content(150.0);
    let fills = fills(flow, 100.0, START);
    assert_eq!(fills.len(), 1);
    assert!(fills[0].overflow);
}

#[test]
fn forced_breaks_end_the_list_of_candidates() {
    let mut flow = GalleyFlow::new();
    flow.content(10.0)
        .break_(BreakKind::Forced)
        .content(10.0)
        .break_(ALLOWED)
        .content(10.0);
    let (problem, mut service) = flow.finish(page(100.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    let first = kernel.first_page();
    assert_eq!(used(&kernel.candidates(&first).to_vec()), [10.0]);
}

#[test]
fn the_cost_of_a_page_follows_the_css_objective() {
    let spec = PageSpec {
        inline_size: 0.0,
        block_size: 100.0,
    };
    let fill = PageFill {
        end: BreakToken(1),
        spec,
        kind: PageKind::Right,
        index: 0,
        used: 90.0,
        end_kind: ALLOWED,
        orphan_violation: false,
        widow_violation: false,
        overflow: false,
        hyphen_end: crate::HyphenLimit::None,
        hyphen_extent: 0.0,
        line_demerits: 0.0,
        line_extent: 0.0,
        choices: ChoiceId::NONE,
        floats_used: 0.0,
        footnote_policy_violations: 0,
        footnote_start_delay: 0,
        footnote_penalty: 0,
        repeated: 0.0,
        placed: FloatList::NONE,
        carry: FloatList::NONE,
    };
    let css = CssObjective::default();
    // 10 px are left on the page
    let slack = CssCost {
        pages: 1,
        slack: CssCost::slack_of(10.0),
        ..CssCost::default()
    };
    assert_eq!(slack.slack, 640 * 640 * 640);
    assert_eq!(css.page_cost(&fill, false), Some(slack));
    assert_eq!(
        css.page_cost(&fill, true),
        Some(CssCost {
            pages: 1,
            ..CssCost::default()
        })
    );
    let avoid = PageFill {
        end_kind: BreakKind::Avoid,
        ..fill
    };
    assert_eq!(
        css.page_cost(&avoid, false),
        Some(CssCost {
            avoided_breaks: 1,
            ..slack
        })
    );
    let widow = PageFill {
        widow_violation: true,
        orphan_violation: true,
        ..fill
    };
    assert_eq!(
        css.page_cost(&widow, false),
        Some(CssCost {
            orphans_and_widows: 1,
            ..slack
        })
    );
    // how empty a page is does not matter where it ends at a forced break
    let forced = PageFill {
        end_kind: BreakKind::Forced,
        ..fill
    };
    assert_eq!(
        css.page_cost(&forced, true),
        Some(CssCost {
            pages: 1,
            ..CssCost::default()
        })
    );
    assert_eq!(
        css.page_cost(&forced, false),
        Some(CssCost {
            pages: 1,
            ..CssCost::default()
        })
    );
    let overflow = PageFill {
        overflow: true,
        used: 150.0,
        end_kind: BreakKind::Avoid,
        ..fill
    };
    assert_eq!(
        css.page_cost(&overflow, false),
        Some(CssCost {
            overflows: 1,
            pages: 1,
            ..CssCost::default()
        })
    );
}

#[test]
fn starting_a_footnote_one_page_late_costs_more_than_an_extra_page() {
    let extra_page = CssCost {
        pages: 2,
        ..CssCost::default()
    };
    let late_note = CssCost {
        pages: 1,
        footnote_start_delay: 1,
        ..CssCost::default()
    };
    assert!(late_note > extra_page);
}

#[test]
fn a_cost_is_compared_by_its_fields_in_the_order_of_their_priority() {
    // a page that does not fit is worse than any number of avoided breaks, which are worse than
    // any number of widows, which are worse than any amount of empty pages
    let cost = |overflows, avoided_breaks, orphans_and_widows, slack: u128| CssCost {
        overflows,
        avoided_breaks,
        orphans_and_widows,
        pages: 0,
        footnote_policy_violations: 0,
        footnote_start_delay: 0,
        footnotes: 0,
        slack,
    };
    assert!(cost(1, 0, 0, 0) > cost(0, 1000, 1000, u128::MAX / 2));
    assert!(cost(0, 1, 0, 0) > cost(0, 0, 1000, u128::MAX / 2));
    assert!(cost(0, 0, 1, 0) > cost(0, 0, 0, u128::MAX / 2));
    assert!(cost(0, 0, 0, 2) > cost(0, 0, 0, 1));
    // a page more is worse than any amount of room on the pages, and better than a widow
    let pages = |pages, slack| CssCost {
        pages,
        ..cost(0, 0, 0, slack)
    };
    assert!(pages(2, 0) > pages(1, u128::MAX / 2));
    assert!(cost(0, 0, 1, 0) > pages(1000, u128::MAX / 2));
    // rounding errors of single precision positions do not make costs differ
    assert_eq!(CssCost::slack_of(20.8), CssCost::slack_of(20.800_04));
    // the sum adds the fields
    assert_eq!(cost(1, 2, 3, 4).plus(&cost(1, 1, 1, 1)), cost(2, 3, 4, 5));
}

fn solve(flow: GalleyFlow, block_size: f32) -> (Vec<Position>, Vec<PageFill>) {
    let (problem, mut service) = flow.finish(page(block_size));
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    let pages = kernel
        .realize(&solution)
        .expect("the solution of the exact solver is valid");
    (
        solution
            .pages
            .iter()
            .map(|start| kernel.position(start.at))
            .collect(),
        pages,
    )
}

#[test]
fn a_walk_and_the_labels_that_it_expanded_are_counted() {
    let mut flow = GalleyFlow::new();
    flow.content(20.0)
        .paragraph(&[10.0, 10.0], 1, 1, false)
        .content(20.0);
    let (problem, mut service) = flow.finish(page(100.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    assert_eq!(
        kernel.walk_stats(),
        WalkStats::default(),
        "a kernel that has not walked did nothing"
    );
    let start = PageStart {
        at: kernel.intern(START),
        index: 0,
        carry: FloatList::NONE,
    };

    let before = kernel.walk_stats();
    kernel.candidates(&start);
    let after = kernel.walk_stats();
    assert_eq!(
        after.since(&before).walks,
        1,
        "a call of `candidates` is one walk"
    );
    assert!(
        after.labels > 0,
        "the walk expands the ways of the paragraph in it"
    );
    assert_eq!(
        after.since(&after),
        WalkStats::default(),
        "the work after `after` is none"
    );
}

#[test]
fn the_counts_cover_a_whole_solve_and_do_not_change_it() {
    let mut flow = GalleyFlow::new();
    flow.content(20.0)
        .paragraph(&[10.0, 10.0, 10.0], 1, 1, false)
        .break_(ALLOWED)
        .content(20.0);
    let (problem, mut service) = flow.finish(page(50.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    let stats = kernel.walk_stats();
    assert!(
        stats.walks > 1,
        "a document of more than one page is more than one walk"
    );
    assert!(
        stats.labels > 0,
        "the paragraphs of the document are walked for labels"
    );
    assert!(
        kernel.realize(&solution).is_ok(),
        "the counters do not touch the solution"
    );
}

#[test]
fn the_exact_solver_fills_pages_and_avoids_avoid_breaks() {
    let mut flow = GalleyFlow::new();
    flow.content(50.0)
        .break_(BreakKind::Avoid)
        .content(40.0)
        .break_(ALLOWED)
        .content(40.0);
    // [50 40] [40] costs 10^3; [50] [40 40] costs 50^3 and an avoid break
    let (starts, pages) = solve(flow, 100.0);
    assert_eq!(starts, [START, Position::Item(4)]);
    assert_eq!(used(&pages), [90.0, 40.0]);
}

#[test]
fn the_exact_solver_takes_forced_breaks() {
    let mut flow = GalleyFlow::new();
    flow.content(10.0)
        .break_(BreakKind::Forced)
        .content(10.0)
        .break_(ALLOWED)
        .content(10.0);
    let (starts, _) = solve(flow, 100.0);
    assert_eq!(starts, [START, Position::Item(2)]);
}

#[test]
fn the_exact_solver_keeps_the_widows_of_a_paragraph() {
    // five lines on pages of three: [3] [2] has no violation, [4] [1] a widow
    let (starts, pages) = solve(paragraph(5, 2, 2), 40.0);
    assert_eq!(starts, [START, cut(0, 3)]);
    assert!(
        pages
            .iter()
            .all(|fill| !fill.orphan_violation && !fill.widow_violation)
    );
    // the cut after the second line is as good as the one after the third on pages of two
    // lines, and the better filled first page wins
    let (starts, _) = solve(paragraph(5, 2, 2), 30.0);
    assert_eq!(starts, [START, cut(0, 3)]);
}

#[test]
fn the_exact_solver_gives_an_overflowing_item_its_own_page() {
    let mut flow = GalleyFlow::new();
    flow.content(50.0)
        .break_(ALLOWED)
        .content(150.0)
        .break_(ALLOWED)
        .content(50.0);
    let (starts, pages) = solve(flow, 100.0);
    assert_eq!(starts, [START, Position::Item(2), Position::Item(4)]);
    assert!(pages[1].overflow);
}

#[test]
fn an_empty_document_has_one_page_that_realizes() {
    let (starts, pages) = solve(GalleyFlow::new(), 100.0);
    assert_eq!(starts, [START]);
    assert!(pages.is_empty());
}

#[test]
fn realize_rejects_what_is_not_a_page_sequence() {
    let mut flow = GalleyFlow::new();
    flow.content(60.0)
        .break_(ALLOWED)
        .content(60.0)
        .break_(ALLOWED)
        .content(60.0);
    let (problem, mut service) = flow.finish(page(100.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    let mut solution = |pages: &[usize]| Solution {
        choices: vec![],
        pages: pages
            .iter()
            .enumerate()
            .map(|(index, &item)| PageStart {
                at: kernel.intern(Position::Item(item)),
                index,
                carry: FloatList::NONE,
            })
            .collect(),
    };
    let (ok, from_second, two_at_once, backwards) = (
        solution(&[0, 2, 4]),
        solution(&[2, 4]),
        solution(&[0, 4]),
        solution(&[0, 2, 2]),
    );
    assert!(kernel.realize(&ok).is_ok());
    // not from the start
    assert_eq!(kernel.realize(&from_second), Err(Invalid::FirstPage));
    // two items do not fit on a page
    assert_eq!(
        kernel.realize(&two_at_once),
        Err(Invalid::NotACandidate { page: 0 })
    );
    // going backwards
    assert_eq!(
        kernel.realize(&backwards),
        Err(Invalid::NotACandidate { page: 1 })
    );
    assert_eq!(
        kernel.realize(&Solution::new(vec![])),
        Err(Invalid::FirstPage)
    );
}

struct Rng(u64);

impl Rng {
    fn next(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % below
    }
}

/// The break points of the paginator that the exact solver replaces, as they were handed to
/// `compute_breakpoints`.
struct Reference {
    advance: Vec<f32>,
    forced: Vec<bool>,
    avoid: Vec<bool>,
    /// (paragraph, lines in front of the break, total, orphans, widows)
    in_lines: Vec<Option<(usize, usize, usize, usize, usize)>>,
    heights: Vec<f32>,
}

fn reference_violation(reference: &Reference, from: usize, to: usize) -> bool {
    if let Some(end) = reference.in_lines[to] {
        let start = reference.in_lines[from]
            .filter(|start| start.0 == end.0)
            .map_or(0, |start| start.1);
        if end.1 - start < end.3 {
            return true;
        }
    }
    if let Some(start) = reference.in_lines[from] {
        let end = reference.in_lines[to]
            .filter(|end| end.0 == start.0)
            .map_or(start.2, |end| end.1);
        if end - start.1 < start.4 {
            return true;
        }
    }
    false
}

fn reference_solution(reference: &Reference) -> Vec<usize> {
    let count = reference.advance.len();
    let last = count - 1;
    let mut sequence = compute_breakpoints(count, &mut |from, to| {
        // a page does not span a forced break
        if reference.forced[from + 1..to].iter().any(|&forced| forced) {
            return f64::INFINITY;
        }
        let height = reference.advance[to] - reference.advance[from];
        let content = reference.heights[from];
        if height > content {
            // (The paginator had 1e30 here. A sum with it has no digits left for any cost below
            // 1e14, so every pagination of a flow with such a page cost the same and the earliest
            // one won, whatever it broke. The typed cost compares the rest, so the reference has
            // a cost that leaves room for them.)
            if to == from + 1 { 1e18 } else { f64::INFINITY }
        } else {
            let mut cost = if reference.forced[to] {
                -1e15
            } else if to == last {
                0.0
            } else {
                (content as f64 - height as f64).powi(3)
            };
            if reference.avoid[to] {
                cost += 1e12;
            }
            if reference_violation(reference, from, to) {
                cost += 1e11;
            }
            // (a page costs more than all the room that the pages can have left, and less than
            // a violation)
            cost + 1e8
        }
    });
    assert_eq!(sequence.pop(), Some(last));
    sequence
}

/// A flow of boxes, paragraphs and breaks that has many ties, with the break points that the
/// old paginator would have found in it.
fn random_problem(rng: &mut Rng) -> (Problem, GalleyService, Reference, Vec<Position>) {
    let mut flow = GalleyFlow::new();
    let mut advance = vec![0.0f32];
    let mut y = 0.0;
    let mut forced = vec![false];
    let mut avoid = vec![false];
    let mut in_lines = vec![None];
    // the number of lines of the paragraphs
    let mut line_counts: HashMap<usize, u32> = HashMap::new();
    let elements = 2 + rng.next(14);
    for element in 0..elements {
        let extent = |rng: &mut Rng| 10.0 * rng.next(5) as f64;
        match rng.next(4) {
            0 | 1 => {
                let e = extent(rng);
                flow.content(e);
                y += e;
            }
            2 => {
                let lines = 2 + rng.next(6) as usize;
                let heights: Vec<f64> = (0..lines)
                    .map(|_| 10.0 * (1 + rng.next(2)) as f64)
                    .collect();
                let (orphans, widows) = (1 + rng.next(3) as u32, 1 + rng.next(3) as u32);
                let avoid_inside = rng.next(4) == 0;
                let id = flow.len();
                line_counts.insert(id, lines as u32);
                flow.paragraph(&heights, orphans, widows, avoid_inside);
                for (line, h) in heights.iter().enumerate() {
                    y += h;
                    if line + 1 < lines {
                        advance.push(y as f32);
                        forced.push(false);
                        avoid.push(avoid_inside);
                        in_lines.push(Some((
                            id,
                            line + 1,
                            lines,
                            orphans as usize,
                            widows as usize,
                        )));
                    }
                }
            }
            _ => {
                // a break is only a break between two items
                if flow.is_empty() || element + 1 == elements {
                    continue;
                }
                let kind = match rng.next(6) {
                    0 => BreakKind::Forced,
                    1 | 2 => BreakKind::Avoid,
                    _ => ALLOWED,
                };
                flow.break_(kind);
                advance.push(y as f32);
                forced.push(kind.is_forced());
                avoid.push(kind == BreakKind::Avoid);
                in_lines.push(None);
            }
        }
    }
    advance.push(y as f32);
    forced.push(false);
    avoid.push(false);
    in_lines.push(None);
    // a trailing break is the end of the document, not a place to break
    if matches!(
        flow.clone().finish(page(0.0)).0.items.last(),
        Some(Item::Break { .. })
    ) {
        advance.remove(advance.len() - 2);
        forced.remove(forced.len() - 2);
        avoid.remove(avoid.len() - 2);
        in_lines.remove(in_lines.len() - 2);
    }
    let count = advance.len();
    let heights: Vec<f32> = (0..count)
        .map(|_| [60.0, 80.0, 100.0][rng.next(3) as usize])
        .collect();
    let (problem, service) = flow.finish(page(0.0));
    if problem.items.is_empty() {
        return random_problem(rng);
    }
    // the places where a page can start, in the order of the flow
    let mut positions = vec![Position::Item(0)];
    for (item, entry) in problem.items.iter().enumerate() {
        match entry {
            Item::Break { .. } if item + 1 < problem.items.len() => {
                positions.push(Position::Item(item + 1))
            }
            Item::Paragraph { .. } => {
                for line in 1..line_counts[&item] {
                    positions.push(cut(item, line));
                }
            }
            _ => {}
        }
    }
    positions.push(Position::Item(problem.items.len()));
    (
        problem,
        service,
        Reference {
            advance,
            forced,
            avoid,
            in_lines,
            heights,
        },
        positions,
    )
}

#[test]
fn the_exact_solver_chooses_what_the_least_weight_subsequence_chose() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut counts: HashMap<usize, usize> = HashMap::new();
    for _ in 0..3000 {
        let (mut problem, mut service, reference, positions) = random_problem(&mut rng);
        assert_eq!(positions.len(), reference.advance.len());
        let specs: HashMap<Position, f32> = positions
            .iter()
            .copied()
            .zip(reference.heights.iter().copied())
            .collect();
        problem.pages = PageTable::new(false, move |position, _| PageSpec {
            inline_size: 0.0,
            block_size: specs[&position],
        })
        .left_right_differ(false);
        let mut kernel = Kernel::new(&problem, &mut service);
        let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
        let chosen: Vec<usize> = solution
            .pages
            .iter()
            .map(|start| {
                let position = kernel.position(start.at);
                positions
                    .iter()
                    .position(|&other| other == position)
                    .unwrap()
            })
            .collect();
        assert_eq!(
            chosen,
            reference_solution(&reference),
            "{:?}",
            problem.items
        );
        assert!(kernel.realize(&solution).is_ok());
        *counts.entry(chosen.len()).or_default() += 1;
    }
    // the test is only worth something if it paginates into many pages
    assert!(counts.keys().any(|&pages| pages >= 4), "{counts:?}");
}

#[test]
fn a_break_to_a_right_page_leaves_a_left_page_empty() {
    let mut flow = GalleyFlow::new();
    flow.content(10.0)
        .break_(BreakKind::ForcedRight)
        .content(10.0)
        .break_(BreakKind::ForcedLeft)
        .content(10.0)
        .break_(BreakKind::ForcedLeft)
        .content(10.0);
    let (problem, mut service) = flow.finish(page(100.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    let numbers: Vec<_> = solution.pages.iter().map(|start| start.index).collect();
    // the first page is a right page, the second is left and empty, the third is right and
    // has the content; the next page is left; the fifth is right, so the sixth is the one
    assert_eq!(numbers, [0, 2, 3, 5]);
    assert!(kernel.realize(&solution).is_ok());
    // a solution that does not leave the page empty is not valid
    let wrong = Solution {
        choices: vec![],
        pages: solution
            .pages
            .iter()
            .enumerate()
            .map(|(index, start)| PageStart { index, ..*start })
            .collect(),
    };
    assert_eq!(
        kernel.realize(&wrong),
        Err(Invalid::NotACandidate { page: 0 })
    );
}

#[test]
fn the_pages_of_a_right_to_left_document_start_on_the_left() {
    let mut flow = GalleyFlow::new();
    flow.content(10.0)
        .break_(BreakKind::ForcedLeft)
        .content(10.0);
    let (mut problem, mut service) = flow.finish(page(100.0));
    problem.pages.rtl = true;
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    // the first page is a left page, so the second is a right page, and the third a left page
    let numbers: Vec<_> = solution.pages.iter().map(|start| start.index).collect();
    assert_eq!(numbers, [0, 2]);
}

#[test]
fn the_geometry_of_a_page_follows_its_kind() {
    // right pages hold two boxes, left pages one
    let table = PageTable::new(false, |_, kind| PageSpec {
        inline_size: 100.0,
        block_size: if kind == PageKind::Left { 45.0 } else { 100.0 },
    });
    let mut flow = GalleyFlow::new();
    for _ in 0..5 {
        flow.content(40.0).break_(ALLOWED);
    }
    flow.content(40.0);
    let (problem, mut service) = flow.finish(table);
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    let pages = kernel.realize(&solution).unwrap();
    let kinds: Vec<_> = pages.iter().map(|fill| fill.kind).collect();
    assert_eq!(
        kinds,
        [
            PageKind::First,
            PageKind::Left,
            PageKind::Right,
            PageKind::Left
        ]
    );
    assert_eq!(used(&pages), [80.0, 40.0, 80.0, 40.0]);
}

/// A paragraph of 80 characters. A line has as many characters as fit the inline size of the
/// page: one for every 10 units. A cut is the number of the character that the next line starts
/// with, so a page that continues the paragraph breaks the rest of it for its own width.
struct Characters;

impl LayoutService for Characters {
    fn extent(&mut self, _: NodeRef, _: f32) -> f64 {
        0.0
    }

    fn lines(&mut self, _: ParId, from: Option<Cut>, page_inline: f32) -> std::rc::Rc<[ParLine]> {
        let per_line = (page_inline / 10.0) as u32;
        let mut lines = vec![];
        let mut at = from.map_or(0, |cut| cut.0);
        while at < 80 {
            at = (at + per_line).min(80);
            lines.push(ParLine {
                hyphen_limit: crate::HyphenLimit::None,
                demerits: 0.0,
                badness: 0.0,
                extent: 10.0,
                end: Cut(at),
            });
        }
        lines.into()
    }

    // (the paragraph does not have subtrees)
    fn content_extent(&mut self, _: BoxRef, _: f32) -> f64 {
        0.0
    }

    fn extent_in(&mut self, _: BoxRef, _: NodeRef, _: f32) -> f64 {
        0.0
    }

    fn lines_in(
        &mut self,
        _: BoxRef,
        par: ParId,
        from: Option<Cut>,
        inline: f32,
    ) -> std::rc::Rc<[ParLine]> {
        self.lines(par, from, inline)
    }
}

#[test]
fn a_paragraph_is_cut_for_the_width_of_each_page() {
    let items = vec![Item::Paragraph {
        id: ParId(0),
        orphans: 1,
        widows: 1,
        avoid_inside: false,
    }];
    // the first page is 80 wide and 40 high: four lines of eight characters. The other pages are
    // 40 wide: four lines of four characters.
    let table = PageTable::new(false, |_, kind| PageSpec {
        inline_size: if kind == PageKind::First { 80.0 } else { 40.0 },
        block_size: 40.0,
    });
    let problem = Problem::new(table, items);
    let mut service = Characters;
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    let cuts: Vec<_> = solution
        .pages
        .iter()
        .map(|start| kernel.position(start.at))
        .collect();
    // 32 characters on the first page, then 16 on each of the three others
    assert_eq!(cuts, [START, cut(0, 32), cut(0, 48), cut(0, 64)]);
    let pages = kernel.realize(&solution).unwrap();
    assert_eq!(used(&pages), [40.0; 4]);
    assert!(pages.iter().all(|fill| !fill.overflow));
}

/// The columns of a flow that is balanced in `columns` columns that can hold `block_size`, as
/// the content of every column.
fn balanced(flow: GalleyFlow, columns: usize, block_size: f32) -> Vec<f32> {
    let (problem, mut service) = flow.finish(page(block_size));
    let problem = problem
        .with_level(BreakLevel::Column)
        .with_page_limit(columns);
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = balance(&mut kernel);
    let pages = kernel
        .realize(&solution)
        .expect("the solution of balancing is valid");
    used(&pages)
}

fn items(count: usize) -> GalleyFlow {
    let mut flow = GalleyFlow::new();
    for index in 0..count {
        if index > 0 {
            flow.break_at(ALLOWED, BreakLevel::Column);
        }
        flow.content(20.0);
    }
    flow
}

#[test]
fn a_break_of_the_other_level_is_no_break() {
    let flow = |level| {
        let mut flow = GalleyFlow::new();
        flow.content(10.0)
            .break_at(BreakKind::Forced, level)
            .content(10.0)
            .break_at(BreakKind::Avoid, level)
            .content(10.0);
        flow
    };
    let used_of = |flow: GalleyFlow, level| {
        let (problem, mut service) = flow.finish(page(100.0));
        let problem = problem.with_level(level);
        let mut kernel = Kernel::new(&problem, &mut service);
        let first = kernel.first_page();
        used(&kernel.candidates(&first).to_vec())
    };
    // on pages, a forced page break ends the page, and nothing else is possible
    assert_eq!(used_of(flow(BreakLevel::Page), BreakLevel::Page), [10.0]);
    // a column break is no break on a page: the avoid break is a break that can be taken, and so
    // is the one that was forced
    assert_eq!(
        used_of(flow(BreakLevel::Column), BreakLevel::Page),
        [10.0, 20.0, 30.0]
    );
    // in columns it is the other way round
    assert_eq!(
        used_of(flow(BreakLevel::Column), BreakLevel::Column),
        [10.0]
    );
    assert_eq!(
        used_of(flow(BreakLevel::Page), BreakLevel::Column),
        [10.0, 20.0, 30.0]
    );
    // an avoid break of the other level is not avoided
    let (problem, mut service) = flow(BreakLevel::Column).finish(page(100.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    let first = kernel.first_page();
    let ends: Vec<BreakKind> = kernel
        .candidates(&first)
        .to_vec()
        .iter()
        .map(|fill| fill.end_kind)
        .collect();
    assert!(
        ends.iter().all(|kind| *kind == BreakKind::Allowed),
        "{ends:?}"
    );
}

#[test]
fn the_last_page_that_there_can_be_takes_the_rest() {
    // ten boxes of 20 on pages that hold 60, but there are two pages at most
    let (problem, mut service) = items(10).finish(page(60.0));
    let problem = problem.with_page_limit(2);
    let mut kernel = Kernel::new(&problem, &mut service);
    let first = kernel.first_page();
    // the first page ends after one, two or three boxes
    assert_eq!(
        used(&kernel.candidates(&first).to_vec()),
        [20.0, 40.0, 60.0]
    );
    let fill = kernel.candidates(&first).to_vec()[2];
    let second = kernel.next_page(&first, &fill).unwrap();
    // the second takes the rest, and does not fit: 140 for 7 boxes with the break in between
    let fills = kernel.candidates(&second).to_vec();
    assert_eq!(used(&fills), [140.0]);
    assert!(fills[0].overflow);
    assert!(kernel.is_end(fills[0].end));
}

#[test]
fn balanced_columns_are_as_low_as_they_can_be_and_the_first_ones_are_the_fullest() {
    assert_eq!(balanced(items(6), 3, 1000.0), [40.0, 40.0, 40.0]);
    assert_eq!(balanced(items(5), 2, 1000.0), [60.0, 40.0]);
    // 5 boxes in three columns: two, two and one
    assert_eq!(balanced(items(5), 3, 1000.0), [40.0, 40.0, 20.0]);
    // there are more columns than boxes
    assert_eq!(balanced(items(2), 3, 1000.0), [20.0, 20.0]);
    assert_eq!(balanced(items(1), 2, 1000.0), [20.0]);
    // one column
    assert_eq!(balanced(items(3), 1, 1000.0), [60.0]);
}

#[test]
fn balanced_columns_are_within_the_height_that_there_is() {
    // six boxes in a height of 100: three and three
    assert_eq!(balanced(items(6), 2, 100.0), [60.0, 60.0]);
    // ten boxes in two columns of 60: the first is as full as it can be, and the last overflows
    let (problem, mut service) = items(10).finish(page(60.0));
    let problem = problem.with_level(BreakLevel::Column).with_page_limit(2);
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = balance(&mut kernel);
    let pages = kernel.realize(&solution).unwrap();
    assert_eq!(used(&pages), [60.0, 140.0]);
    assert_eq!([pages[0].overflow, pages[1].overflow], [false, true]);
}

#[test]
fn balanced_columns_respect_forced_breaks_and_break_where_they_are_allowed_to() {
    // a forced column break after the first of five boxes leaves the balance nothing to choose
    let mut flow = GalleyFlow::new();
    flow.content(20.0)
        .break_at(BreakKind::Forced, BreakLevel::Column);
    for index in 0..4 {
        if index > 0 {
            flow.break_at(ALLOWED, BreakLevel::Column);
        }
        flow.content(20.0);
    }
    assert_eq!(balanced(flow, 2, 1000.0), [20.0, 80.0]);

    // A (20) B (20) C (40, unbreakable) D (20) in two columns: [A, B] and [C, D]
    let mut flow = GalleyFlow::new();
    flow.content(20.0)
        .break_at(ALLOWED, BreakLevel::Column)
        .content(20.0)
        .break_at(ALLOWED, BreakLevel::Column)
        .content(40.0)
        .break_at(ALLOWED, BreakLevel::Column)
        .content(20.0);
    assert_eq!(balanced(flow, 2, 1000.0), [40.0, 60.0]);

    // the break after the second of four boxes is to be avoided: three and one
    let mut flow = GalleyFlow::new();
    flow.content(20.0)
        .break_at(ALLOWED, BreakLevel::Column)
        .content(20.0)
        .break_at(BreakKind::Avoid, BreakLevel::Column)
        .content(20.0)
        .break_at(ALLOWED, BreakLevel::Column)
        .content(20.0);
    assert_eq!(balanced(flow, 2, 1000.0), [60.0, 20.0]);
}

#[test]
fn balanced_columns_cut_a_paragraph_where_the_widows_allow_it() {
    // A paragraph of 7 lines of 10 in two columns, at least 2 lines at each end: 4 and 3
    let mut flow = GalleyFlow::new();
    flow.paragraph(&[10.0; 7], 2, 2, false);
    assert_eq!(balanced(flow, 2, 1000.0), [40.0, 30.0]);
    // 3 lines with orphans and widows of 2 cannot be cut: they stay in one column
    let mut flow = GalleyFlow::new();
    flow.paragraph(&[10.0; 3], 2, 2, false);
    assert_eq!(balanced(flow, 2, 1000.0), [30.0]);
}

/// An objective that takes the maximum of the costs of the pages, which is the cost of a page.
struct Tallest;

impl Objective for Tallest {
    type Cost = f64;

    fn zero(&self) -> f64 {
        0.0
    }

    fn page_cost(&self, fill: &PageFill, _is_last: bool) -> Option<f64> {
        Some(fill.used as f64)
    }

    fn combine(&self, so_far: &f64, page: &f64, _index: usize) -> f64 {
        so_far.max(*page)
    }
}

#[test]
fn the_exact_solver_minimises_what_the_objective_combines() {
    // the sum of the heights is the same for any pagination of these boxes in two pages, and
    // the sum of the squares is least where they are the same height: the objective takes the
    // maximum, which is the same
    let mut flow = GalleyFlow::new();
    flow.content(30.0)
        .break_(ALLOWED)
        .content(30.0)
        .break_(ALLOWED)
        .content(30.0)
        .break_(ALLOWED)
        .content(30.0);
    let (problem, mut service) = flow.finish(page(100.0));
    let problem = problem.with_page_limit(2);
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(Tallest).solve(&mut kernel);
    let pages = kernel.realize(&solution).unwrap();
    assert_eq!(used(&pages), [60.0, 60.0]);
    // with the sum, which is what pages are made of, the fullest pages win
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    let pages = kernel.realize(&solution).unwrap();
    assert_eq!(used(&pages), [90.0, 30.0]);
}

// Containers that are split over pages.

/// A container of `count` boxes of 20 in `columns` columns, as the content of a flow.
fn container(count: usize, columns: usize, fill: ColumnFill) -> GalleyFlow {
    let mut inner = items(count);
    // the container is one box in the flow of the page
    let mut flow = GalleyFlow::new();
    flow.container(std::mem::take(&mut inner), columns, fill, (0.0, 0.0));
    flow
}

/// The pages of a flow of the exact solver: where each one starts, and what it holds.
fn container_pages(flow: GalleyFlow, block_size: f32) -> (Vec<Position>, Vec<PageFill>) {
    solve(flow, block_size)
}

fn in_container(item: usize, inner: usize) -> Position {
    Position::InContainer {
        item,
        cut: ContainerCut::at_item(inner),
    }
}

#[test]
fn a_container_that_fits_is_one_fragment_with_balanced_columns() {
    let (pages, fills) = container_pages(container(5, 2, ColumnFill::Balance), 100.0);
    assert_eq!(pages, [START]);
    // three boxes and two (the breaks between the boxes are items, too)
    assert_eq!(used(&fills), [60.0]);
    // filled in turn, the columns are the ones of the page
    let (pages, fills) = container_pages(container(5, 2, ColumnFill::Auto), 100.0);
    assert_eq!(pages, [START]);
    assert_eq!(used(&fills), [100.0]);
}

#[test]
fn a_container_that_does_not_fit_has_a_fragment_on_every_page() {
    // 25 boxes in two columns of five: two full fragments, then five boxes balanced as 3 and 2
    let (pages, fills) = container_pages(container(25, 2, ColumnFill::Balance), 100.0);
    assert_eq!(used(&fills), [100.0, 100.0, 60.0]);
    // the container is one item, and a fragment starts inside it, in front of its eleventh and
    // twenty-first box (the breaks are items, too: the box number n is the item 2 * n)
    assert_eq!(pages, [START, in_container(0, 20), in_container(0, 40)]);
    let (_, fills) = container_pages(container(25, 2, ColumnFill::Auto), 100.0);
    assert_eq!(used(&fills), [100.0, 100.0, 100.0]);
}

#[test]
fn only_the_last_fragment_is_balanced_unless_all_of_them_are() {
    // a forced break of the page level after the sixth box: the first fragment has six boxes
    let content = |fill| {
        let mut inner = items(6);
        inner.break_at(BreakKind::Forced, BreakLevel::Page);
        inner.content(20.0);
        let mut flow = GalleyFlow::new();
        flow.container(inner, 2, fill, (0.0, 0.0));
        flow
    };
    // (the sixth box is in the first column of five and the second: not balanced)
    let (_, fills) = container_pages(content(ColumnFill::Balance), 100.0);
    assert_eq!(used(&fills), [100.0, 20.0]);
    assert_eq!(fills[0].end_kind, BreakKind::Forced);
    let (_, fills) = container_pages(content(ColumnFill::BalanceAll), 100.0);
    assert_eq!(used(&fills), [60.0, 20.0]);
    assert_eq!(fills[0].end_kind, BreakKind::Forced);
}

#[test]
fn a_forced_page_break_in_a_container_continues_it_on_the_next_page() {
    // three boxes, a break, three boxes
    let mut inner = items(3);
    inner.break_at(BreakKind::Forced, BreakLevel::Page);
    inner
        .content(20.0)
        .break_at(ALLOWED, BreakLevel::Column)
        .content(20.0);
    inner.break_at(ALLOWED, BreakLevel::Column).content(20.0);
    let mut flow = GalleyFlow::new();
    flow.container(inner, 2, ColumnFill::Auto, (0.0, 0.0));
    let (pages, fills) = container_pages(flow, 100.0);
    // (items: box, break, box, break, box, forced break, box, ...)
    assert_eq!(pages, [START, in_container(0, 6)]);
    assert_eq!(used(&fills), [60.0, 60.0]);
}

#[test]
fn a_container_in_the_middle_of_a_page_has_what_is_left_of_it() {
    // 40 of content in front of the container leave 60: three boxes per column
    let mut flow = GalleyFlow::new();
    flow.content(40.0).break_(ALLOWED);
    let mut inner = items(8);
    inner.break_at(ALLOWED, BreakLevel::Column);
    flow.container(inner, 2, ColumnFill::Auto, (0.0, 0.0));
    let (pages, fills) = container_pages(flow, 100.0);
    // the first page has the 40 and a full fragment of six boxes, the second the other three
    assert_eq!(used(&fills), [100.0, 40.0]);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[1], in_container(2, 12));
}

#[test]
fn the_content_after_a_container_starts_where_its_last_fragment_ends() {
    let mut flow = GalleyFlow::new();
    flow.container(items(12), 2, ColumnFill::Balance, (0.0, 0.0));
    flow.break_(ALLOWED).content(30.0);
    let (pages, fills) = container_pages(flow, 100.0);
    // two columns of five and a fragment of two boxes, balanced (one and one), and the
    // box after it
    assert_eq!(used(&fills), [100.0, 20.0 + 30.0]);
    assert_eq!(pages.len(), 2);
}

#[test]
fn a_container_that_cannot_hold_a_box_gets_a_page_of_its_own_for_it() {
    // a box of 150 in a container on a page of 100
    let mut inner = GalleyFlow::new();
    inner.content(150.0);
    let mut flow = GalleyFlow::new();
    flow.content(10.0).break_(ALLOWED);
    flow.container(inner, 2, ColumnFill::Balance, (0.0, 0.0));
    let (pages, fills) = container_pages(flow, 100.0);
    // the container does not start on the first page: nothing of it fits
    assert_eq!(pages.len(), 2);
    assert_eq!(used(&fills), [10.0, 150.0]);
    assert!(fills[1].overflow);
}

#[test]
fn the_padding_of_a_container_is_part_of_its_first_and_last_fragment() {
    // an edge of 10 on top and 5 at the bottom
    let mut flow = GalleyFlow::new();
    flow.container(items(15), 2, ColumnFill::Balance, (10.0, 5.0));
    let (_, fills) = container_pages(flow, 100.0);
    // 15 boxes: the first fragment has 90 for its columns (the edge is on top): four boxes in
    // each, 80 and 10 for the edge. The seven boxes that are left are balanced as four and three,
    // 80 and the edge at the bottom: 85.
    assert_eq!(used(&fills), [90.0, 85.0]);
}

#[test]
fn the_fragments_that_a_page_has_are_listed_for_its_layout() {
    let mut flow = GalleyFlow::new();
    flow.content(40.0).break_(ALLOWED);
    flow.container(items(8), 2, ColumnFill::Auto, (0.0, 0.0));
    let (problem, mut service) = flow.finish(page(100.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    let pages = kernel.realize(&solution).unwrap();
    let first = kernel.fragments(&solution.pages[0], pages[0].end);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].from, None);
    assert_eq!(first[0].available, 60.0);
    assert_eq!(first[0].end, Some(ContainerCut::at_item(12)));
    let second = kernel.fragments(&solution.pages[1], pages[1].end);
    assert_eq!(second[0].from, Some(ContainerCut::at_item(12)));
    assert_eq!(second[0].available, 100.0);
    assert_eq!(second[0].end, None);
}

#[test]
fn a_fragment_that_breaks_a_rule_inside_makes_the_container_start_on_the_next_page() {
    // A paragraph of three lines of 10 in two columns has room for two lines on the first page: it
    // would be an orphan in one column and a widow in the other. The container starts on the next
    // page, where the three lines are in one column.
    let mut flow = GalleyFlow::new();
    flow.content(80.0).break_(ALLOWED);
    let mut inner = GalleyFlow::new();
    inner.paragraph(&[10.0; 3], 2, 2, false);
    flow.container(inner, 2, ColumnFill::Balance, (0.0, 0.0));
    let (pages, fills) = container_pages(flow, 100.0);
    assert_eq!(pages, [START, Position::Item(2)]);
    assert_eq!(used(&fills), [80.0, 30.0]);
    assert!(
        fills
            .iter()
            .all(|fill| !fill.orphan_violation && !fill.widow_violation)
    );
}

#[test]
fn the_lines_that_the_next_fragment_starts_with_are_counted_against_the_widows() {
    // 61 lines of 10 in two columns of 300: the lines of a page are 30 and 29, so that the next
    // fragment has two lines and not one
    let mut inner = GalleyFlow::new();
    inner.paragraph(&[10.0; 61], 2, 2, false);
    let mut flow = GalleyFlow::new();
    flow.container(inner, 2, ColumnFill::Balance, (0.0, 0.0));
    let (problem, mut service) = flow.finish(page(300.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    let fills = kernel.realize(&solution).unwrap();
    assert_eq!(used(&fills), [300.0, 20.0]);
    assert!(
        fills
            .iter()
            .all(|fill| !fill.widow_violation && !fill.orphan_violation)
    );
    // the second fragment starts 59 lines into the paragraph
    let second = kernel.position(solution.pages[1].at);
    assert_eq!(
        second,
        Position::InContainer {
            item: 0,
            cut: ContainerCut {
                item: 0,
                cut: Some(Cut(59)),
                waiting: None
            }
        }
    );
}

#[test]
fn a_problem_can_start_in_the_middle_of_its_items() {
    let mut flow = GalleyFlow::new();
    flow.content(10.0)
        .break_(ALLOWED)
        .content(20.0)
        .break_(ALLOWED)
        .content(30.0);
    let (problem, mut service) = flow.finish(page(100.0));
    let problem = problem.starting_at(Position::Item(2));
    let mut kernel = Kernel::new(&problem, &mut service);
    let first = kernel.first_page();
    assert_eq!(kernel.position(first.at), Position::Item(2));
    assert_eq!(used(&kernel.candidates(&first).to_vec()), [20.0, 50.0]);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    assert_eq!(solution.pages, [first]);
    assert_eq!(used(&kernel.realize(&solution).unwrap()), [50.0]);
}

#[test]
fn the_pages_of_a_fragment_end_where_the_last_of_them_does() {
    // five boxes in two columns of 40: the fragment ends after the fourth box
    let mut inner = GalleyFlow::new();
    for index in 0..5 {
        if index > 0 {
            inner.break_at(ALLOWED, BreakLevel::Column);
        }
        inner.content(20.0);
    }
    let (problem, mut service) = inner.finish(page(40.0));
    let problem = problem
        .with_level(BreakLevel::Column)
        .with_page_limit(2)
        .as_fragment();
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    // two pages, and the place where the fragment ends
    let (pages, end) = solution.fragment_end().unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(kernel.position(end.at), Position::Item(8));
    assert_eq!(used(&kernel.realize(&solution).unwrap()), [40.0, 40.0]);
    assert!(!kernel.is_end(end.at));
    assert!(kernel.is_final(&end));
}

// The search in a graph, on graphs that are not the pages of a document.

/// A graph given by its edges: `(from, to, cost)`. The nodes are numbered in the order in which
/// they are taken, and the last one is the end.
struct Toy {
    edges: Vec<(usize, usize, u32)>,
    last: usize,
}

impl Graph for Toy {
    type Node = usize;
    type Edge = u32;
    type Key = usize;
    type Rank = usize;

    fn start(&mut self) -> usize {
        0
    }

    fn key(&mut self, node: &usize) -> usize {
        *node
    }

    fn rank(&mut self, key: usize) -> usize {
        key
    }

    fn is_end(&mut self, node: &usize) -> bool {
        *node == self.last
    }

    fn edges(&mut self, node: &usize, out: &mut Vec<(u32, usize)>) {
        out.extend(
            self.edges
                .iter()
                .filter(|(from, ..)| from == node)
                .map(|&(_, to, cost)| (cost, to)),
        );
    }
}

fn toy_path(edges: &[(usize, usize, u32)], last: usize, sum: bool) -> Option<Vec<usize>> {
    let mut graph = Toy {
        edges: edges.to_vec(),
        last,
    };
    let path = shortest_path(
        &mut graph,
        0u32,
        &mut |edge: &u32| Some(*edge),
        &mut |so_far, edge, _| {
            if sum {
                so_far + edge
            } else {
                (*so_far).max(*edge)
            }
        },
    )?;
    let mut nodes = path.nodes;
    nodes.push(path.end);
    Some(nodes)
}

#[test]
fn the_search_finds_the_cheapest_path_of_any_graph() {
    // 0 -> 1 -> 3 costs 10 and 0 -> 2 -> 3 costs 9
    let edges = [(0, 1, 5), (1, 3, 5), (0, 2, 1), (2, 3, 8)];
    assert_eq!(toy_path(&edges, 3, true), Some(vec![0, 2, 3]));
    // the maximum of the costs of the edges is 5 and 8: the other path is the one
    assert_eq!(toy_path(&edges, 3, false), Some(vec![0, 1, 3]));
}

#[test]
fn of_paths_that_cost_the_same_the_one_that_goes_through_the_earlier_node_wins() {
    let edges = [(0, 2, 1), (0, 1, 1), (2, 3, 1), (1, 3, 1)];
    assert_eq!(toy_path(&edges, 3, true), Some(vec![0, 1, 3]));
}

#[test]
fn a_graph_without_a_way_to_its_end_has_no_path() {
    assert_eq!(toy_path(&[(0, 1, 1)], 2, true), None);
}

#[test]
fn an_edge_that_cannot_be_taken_is_left_out() {
    let mut graph = Toy {
        edges: vec![(0, 1, 1), (0, 2, 7), (1, 3, 1), (2, 3, 1)],
        last: 3,
    };
    // the cheap way is not allowed
    let path = shortest_path(
        &mut graph,
        0u32,
        &mut |edge: &u32| (*edge != 1).then_some(*edge),
        &mut |so_far, edge, _| so_far + edge,
    );
    assert!(
        path.is_none(),
        "every way to the end has an edge of cost 1: {path:?}"
    );
}

// A page that ends at any cut of a paragraph, not only where a line of the paragraph ends.

/// A layout service with paragraphs that can be broken after any of their units, which are 10
/// high. It breaks a paragraph into lines of three units, and a part of it that ends at a cut
/// into lines of three units, too, and a shorter last line. A cut is the number of units in front
/// of it.
struct Units {
    units: Vec<u32>,
    note: Option<Cut>,
}

impl Units {
    fn chunk(from: u32, to: u32) -> Vec<ParLine> {
        let mut lines = vec![];
        let mut at = from;
        while at < to {
            let end = (at + 3).min(to);
            lines.push(ParLine {
                hyphen_limit: crate::HyphenLimit::None,
                demerits: 0.0,
                badness: 0.0,
                extent: 10.0 * f64::from(end - at),
                end: Cut(end),
            });
            at = end;
        }
        lines
    }
}

impl LayoutService for Units {
    fn extent(&mut self, _node: NodeRef, _page_inline: f32) -> f64 {
        unimplemented!("the flows of these tests have only paragraphs")
    }

    fn lines(
        &mut self,
        par: ParId,
        from: Option<Cut>,
        _page_inline: f32,
    ) -> std::rc::Rc<[ParLine]> {
        Self::chunk(from.map_or(0, |cut| cut.0), self.units[par.0 as usize]).into()
    }

    fn lines_to(
        &mut self,
        par: ParId,
        from: Option<Cut>,
        to: Cut,
        _page_inline: f32,
    ) -> std::rc::Rc<[ParLine]> {
        assert!(to.0 <= self.units[par.0 as usize]);
        Self::chunk(from.map_or(0, |cut| cut.0), to.0).into()
    }

    fn footnote_calls(
        &self,
        _: ParId,
        from: Option<Cut>,
        to: Option<Cut>,
    ) -> Vec<crate::FootnoteCall> {
        match self.note {
            Some(at)
                if from.is_none_or(|from| from.0 < at.0) && to.is_none_or(|to| at.0 <= to.0) =>
            {
                vec![crate::FootnoteCall {
                    note: BoxRef(0),
                    policy: crate::FootnotePolicy::Auto,
                }]
            }
            _ => vec![],
        }
    }

    fn float_extent(&mut self, _: BoxRef, _: f32) -> f64 {
        40.0
    }

    fn content_extent(&mut self, _root: BoxRef, _inline: f32) -> f64 {
        unimplemented!()
    }

    fn extent_in(&mut self, _root: BoxRef, _node: NodeRef, _inline: f32) -> f64 {
        unimplemented!()
    }

    fn lines_in(
        &mut self,
        _root: BoxRef,
        par: ParId,
        from: Option<Cut>,
        inline: f32,
    ) -> std::rc::Rc<[ParLine]> {
        self.lines(par, from, inline)
    }
}

/// A page of 100 and one paragraph.
fn one_paragraph(orphans: u32, widows: u32) -> Problem {
    Problem::new(
        page(100.0),
        vec![Item::Paragraph {
            id: ParId(0),
            orphans,
            widows,
            avoid_inside: false,
        }],
    )
}

fn end_cut(kernel: &Kernel<'_>, fill: &PageFill) -> Cut {
    match kernel.position(fill.end) {
        Position::InParagraph { cut, .. } => cut,
        other => panic!("the page ends in a paragraph, not at {other:?}"),
    }
}

#[test]
fn a_page_can_end_at_a_cut_that_no_line_of_the_paragraph_ends_at() {
    // ten units: the lines of the paragraph are 3, 3, 3 and 1 units, and end at 3, 6 and 9
    let problem = one_paragraph(1, 1);
    let mut service = Units {
        units: vec![10],
        note: None,
    };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let ends: Vec<Cut> = kernel
        .candidates(&start)
        .to_vec()
        .iter()
        .filter(|fill| matches!(kernel.position(fill.end), Position::InParagraph { .. }))
        .map(|fill| end_cut(&kernel, fill))
        .collect();
    assert_eq!(ends, [Cut(3), Cut(6), Cut(9)]);
    // a page that ends after four units: two lines, of 3 and of 1 unit
    let fill = kernel
        .fill_at(&start, 0, Cut(4))
        .expect("a page can end after four units");
    assert_eq!(end_cut(&kernel, &fill), Cut(4));
    assert_eq!(fill.used, 40.0);
    assert!(!fill.orphan_violation && !fill.widow_violation && !fill.overflow);
    // the next page continues there: lines of three units from the fourth on
    let next = kernel
        .next_page(&start, &fill)
        .expect("the paragraph goes on");
    let rest = kernel.candidates(&next).to_vec();
    assert_eq!(
        rest.last().map(|fill| (fill.used, kernel.is_end(fill.end))),
        Some((60.0, true))
    );
    // a solution with such a page is valid
    let pages = kernel
        .realize(&Solution::new(vec![start, next]))
        .expect("a page can end at any cut");
    assert_eq!(
        pages.iter().map(|fill| fill.used).collect::<Vec<_>>(),
        [40.0, 60.0]
    );
}

#[test]
fn an_explicit_cut_keeps_the_footnote_with_the_text_that_calls_it() {
    let problem = one_paragraph(1, 1);
    let mut service = Units {
        units: vec![10],
        note: Some(Cut(5)),
    };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let before = kernel.fill_at(&start, 0, Cut(4)).unwrap();
    assert_eq!(before.used, 40.0);
    assert!(kernel.float_boxes(before.placed).is_empty());

    let through = kernel.fill_at(&start, 0, Cut(5)).unwrap();
    assert_eq!(through.used, 90.0);
    assert_eq!(
        kernel.float_boxes(through.placed),
        [(BoxRef(0), FloatSide::Footnote)]
    );

    let next = kernel.next_page(&start, &through).unwrap();
    let pages = kernel.realize(&Solution::new(vec![start, next])).unwrap();
    assert_eq!(pages[0].placed, through.placed);
    assert!(kernel.float_boxes(pages[1].placed).is_empty());
}

#[test]
fn the_lines_of_a_page_that_ends_at_any_cut_count_for_orphans_and_widows() {
    // two lines are on the page that ends after four units, and one line of the paragraph is
    // left for the page after it
    let problem = one_paragraph(3, 1);
    let mut service = Units {
        units: vec![10],
        note: None,
    };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let fill = kernel.fill_at(&start, 0, Cut(4)).unwrap();
    assert!(
        fill.orphan_violation,
        "two lines are fewer than the three that orphans asks for"
    );
    // the page after the cut has the lines of units 4 to 10, which are two lines: widows of three
    // are broken there
    let next = kernel.next_page(&start, &fill).unwrap();
    let rest = kernel.candidates(&next).to_vec();
    assert!(
        rest.iter()
            .all(|fill| !fill.widow_violation || kernel.is_end(fill.end))
    );
    let problem = one_paragraph(1, 3);
    let mut service = Units {
        units: vec![10],
        note: None,
    };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let fill = kernel.fill_at(&start, 0, Cut(4)).unwrap();
    let next = kernel.next_page(&start, &fill).unwrap();
    let last = kernel.candidates(&next).to_vec().pop().unwrap();
    assert!(
        last.widow_violation,
        "two lines are left for the page after the cut: fewer than 3"
    );
}

#[test]
fn a_page_that_cannot_end_in_a_paragraph_is_not_listed() {
    let problem = Problem::new(
        page(100.0),
        vec![
            Item::Gap { node: NodeRef(0) },
            Item::Paragraph {
                id: ParId(0),
                orphans: 1,
                widows: 1,
                avoid_inside: false,
            },
        ],
    );
    let mut service = Units {
        units: vec![10],
        note: None,
    };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    // item 0 is not a paragraph, and there is no item 5
    assert!(kernel.fill_at(&start, 0, Cut(4)).is_none());
    assert!(kernel.fill_at(&start, 5, Cut(4)).is_none());
}

#[test]
fn a_service_that_does_not_count_demerits_has_one_way_to_break_a_paragraph() {
    let mut service = Units {
        units: vec![10],
        note: None,
    };
    for extra in [0, 1, 3] {
        let variants = service.variants(ParId(0), None, 300.0, extra);
        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0], service.lines(ParId(0), None, 300.0));
    }
    // (and it has no demerits to count)
    assert!(
        service
            .lines(ParId(0), None, 300.0)
            .iter()
            .all(|line| line.demerits == 0.0)
    );
}

// Pages that choose among the ways to break a paragraph.

/// A layout service with paragraphs of `units` units that has a few ways to break each of them,
/// into lines of 20: lines of three units (the first way), of four (a line fewer, looser), of two
/// (a line more, which is too bad for a tolerance of 200). A cut is the number of units in front of
/// it.
struct Ways {
    units: Vec<u32>,
}

impl Ways {
    /// The lines of `per_line` units from `from` to `to`, whose demerits and badness are given.
    fn breaking(from: u32, to: u32, per_line: u32, demerits: f64, badness: f64) -> Vec<ParLine> {
        let mut lines = vec![];
        let mut at = from;
        while at < to {
            let end = (at + per_line).min(to);
            lines.push(ParLine {
                hyphen_limit: crate::HyphenLimit::None,
                extent: 20.0,
                end: Cut(end),
                demerits,
                badness,
            });
            at = end;
        }
        lines
    }
}

impl LayoutService for Ways {
    fn extent(&mut self, _node: NodeRef, _page_inline: f32) -> f64 {
        unimplemented!()
    }

    fn lines(
        &mut self,
        par: ParId,
        from: Option<Cut>,
        _page_inline: f32,
    ) -> std::rc::Rc<[ParLine]> {
        Self::breaking(
            from.map_or(0, |cut| cut.0),
            self.units[par.0 as usize],
            3,
            100.0,
            0.0,
        )
        .into()
    }

    fn variants(
        &mut self,
        par: ParId,
        from: Option<Cut>,
        _page_inline: f32,
        extra: u32,
    ) -> Vec<std::rc::Rc<[ParLine]>> {
        let (from, total) = (from.map_or(0, |cut| cut.0), self.units[par.0 as usize]);
        let mut ways = vec![Self::breaking(from, total, 3, 100.0, 0.0).into()];
        if extra > 0 {
            // a line fewer: looser lines, which a tolerance of 200 allows
            ways.push(Self::breaking(from, total, 4, 600.0, 150.0).into());
            // a line more: lines that are tighter than they should be
            ways.push(Self::breaking(from, total, 2, 900.0, 300.0).into());
        }
        ways
    }

    fn content_extent(&mut self, _root: BoxRef, _inline: f32) -> f64 {
        unimplemented!()
    }

    fn extent_in(&mut self, _root: BoxRef, _node: NodeRef, _inline: f32) -> f64 {
        unimplemented!()
    }

    fn lines_in(
        &mut self,
        _root: BoxRef,
        par: ParId,
        from: Option<Cut>,
        inline: f32,
    ) -> std::rc::Rc<[ParLine]> {
        self.lines(par, from, inline)
    }
}

fn ways_problem(block: f32, extra: u32) -> Problem {
    Problem::new(
        page(block),
        vec![Item::Paragraph {
            id: ParId(0),
            orphans: 1,
            widows: 1,
            avoid_inside: false,
        }],
    )
    // (the ways of the test service are made for a tolerance of 200: one has lines of badness 300)
    .with_variants(extra, 200.0)
}

#[test]
fn without_variants_a_page_has_one_way_to_break_its_paragraphs() {
    let problem = ways_problem(70.0, 0);
    let mut service = Ways { units: vec![12] };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let fills = kernel.candidates(&start).to_vec();
    assert!(
        fills
            .iter()
            .all(|fill| fill.choices == ChoiceId::NONE && fill.line_demerits == 0.0)
    );
    // 12 units in lines of 3 are four lines of 20: the pages of three lines and of all four
    assert_eq!(
        fills.iter().map(|fill| fill.used).collect::<Vec<_>>(),
        [20.0, 40.0, 60.0]
    );
}

#[test]
fn with_variants_a_page_is_listed_for_every_way_that_fits() {
    let problem = ways_problem(70.0, 1);
    let mut service = Ways { units: vec![12] };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let fills = kernel.candidates(&start).to_vec();
    // the first way has four lines, which do not fit; the second has three lines (four units
    // each), and the whole paragraph is on the page. The third has lines that are too bad.
    let whole: Vec<_> = fills
        .iter()
        .filter(|fill| kernel.is_end(fill.end))
        .collect();
    assert_eq!(whole.len(), 1, "{fills:?}");
    assert_eq!(whole[0].used, 60.0);
    assert_ne!(whole[0].choices, ChoiceId::NONE);
    assert_eq!(
        &*kernel.choices(whole[0].choices),
        &[Choice {
            item: 0,
            variant: 1
        }]
    );
    // its lines have the demerits of the way, three lines of 600, above those of the first three
    // lines of the first way, which are 100 each
    assert_eq!(whole[0].line_demerits, 1500.0);
    assert_eq!(whole[0].line_extent, 20.0);
    // a page that ends in the paragraph has the demerits that its lines have above the first way:
    // none for the pages of the first way
    let cut: Vec<_> = fills
        .iter()
        .filter(|fill| !kernel.is_end(fill.end))
        .collect();
    assert!(!cut.is_empty());
    assert!(cut.iter().any(|fill| fill.line_demerits > 0.0));
    assert!(cut.iter().any(|fill| fill.line_demerits == 0.0));
    // the ways are listed with a page of the same room only once: of two ways that use the same
    // room, the one with the least demerits
    let mut seen = vec![];
    for fill in &fills {
        assert!(!seen.contains(&(fill.end, (fill.used * 64.0).round() as i64, fill.choices)));
        seen.push((fill.end, (fill.used * 64.0).round() as i64, fill.choices));
    }
}

#[test]
fn a_tolerance_keeps_the_ways_with_lines_that_are_too_bad_out() {
    // with a looser tolerance the third way, with a line more, is a way, too
    let problem = ways_problem(500.0, 1).with_variants(1, 400.0);
    let mut service = Ways { units: vec![12] };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let used: Vec<f32> = kernel
        .candidates(&start)
        .to_vec()
        .iter()
        .filter(|fill| kernel.is_end(fill.end))
        .map(|fill| fill.used)
        .collect();
    // four lines of three units, three of four, six of two (in the order of the service's ways)
    assert_eq!(used, [80.0, 60.0, 120.0]);
    let problem = ways_problem(500.0, 1);
    let mut service = Ways { units: vec![12] };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let used: Vec<f32> = kernel
        .candidates(&start)
        .to_vec()
        .iter()
        .filter(|fill| kernel.is_end(fill.end))
        .map(|fill| fill.used)
        .collect();
    assert_eq!(used, [80.0, 60.0]);
}

#[test]
fn the_exact_solver_takes_a_way_to_break_a_paragraph_that_fits_a_page() {
    // the paragraph has four lines of 20 and the page 70: the first way needs two pages, the
    // second has three lines and fits, with the lines that are looser
    for (extra, pages) in [(0, 2), (1, 1)] {
        let problem = ways_problem(70.0, extra);
        let mut service = Ways { units: vec![12] };
        let mut kernel = Kernel::new(&problem, &mut service);
        let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
        assert_eq!(solution.pages.len(), pages, "extra {extra}");
        let fills = kernel.realize(&solution).expect("the solution is valid");
        assert_eq!(fills.len(), pages);
        if extra == 1 {
            assert_eq!(
                &*kernel.choices(fills[0].choices),
                &[Choice {
                    item: 0,
                    variant: 1
                }]
            );
            assert_eq!(solution.choices, [fills[0].choices]);
        } else {
            assert!(solution.choices.is_empty());
        }
    }
}

#[test]
fn a_solution_names_the_ways_that_it_breaks_its_paragraphs() {
    let problem = ways_problem(70.0, 1);
    let mut service = Ways { units: vec![12] };
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    assert!(kernel.realize(&solution).is_ok());
    // another way for the page is a page too: the first way does not fit it, though
    let wrong = Solution {
        choices: vec![ChoiceId::NONE],
        pages: solution.pages.clone(),
    };
    assert_eq!(
        kernel.realize(&wrong),
        Err(Invalid::NotACandidate { page: 0 })
    );
}

#[test]
fn the_rest_of_a_paragraph_after_a_cut_chooses_among_ways_of_its_own() {
    // a page of 40 holds two lines: the paragraph is cut after two lines, and the rest of it is
    // broken from the cut, in ways of its own
    let problem = ways_problem(40.0, 1);
    let mut service = Ways { units: vec![12] };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let first: Vec<_> = kernel.candidates(&start).to_vec();
    let two_lines = first
        .iter()
        .find(|fill| fill.used == 40.0)
        .expect("a page of two lines");
    let next = kernel
        .next_page(&start, two_lines)
        .expect("the paragraph goes on");
    let rest = kernel.candidates(&next).to_vec();
    // from the cut after six units, the rest is six units: two lines of three, or of four and two
    assert!(rest.iter().any(|fill| kernel.is_end(fill.end)));
    assert!(rest.iter().any(|fill| fill.line_demerits > 0.0));
    assert!(rest.iter().any(|fill| fill.line_demerits == 0.0));
}

#[test]
fn a_page_pays_only_for_the_lines_that_are_worse_than_those_of_the_first_way() {
    // a document in which a paragraph has other ways to break it is not paginated differently if
    // the pages take the first way: the lines of a page that has more of them do not cost more
    let problem = ways_problem(1000.0, 1);
    let mut service = Ways {
        units: vec![12, 12, 12],
    };
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let fills = kernel.candidates(&start).to_vec();
    let first_way = fills
        .iter()
        .filter(|fill| fill.choices == ChoiceId::NONE)
        .collect::<Vec<_>>();
    assert!(!first_way.is_empty());
    assert!(
        first_way.iter().all(|fill| fill.line_demerits == 0.0),
        "{first_way:?}"
    );
}

/// The pages of a flow with floats: the items of the floats that every page shows, and how much
/// of the page the floats take, and the number of items of the flow that the page ends in front of.
fn solve_floats(flow: GalleyFlow, block_size: f32) -> Vec<(Vec<usize>, f32, usize)> {
    let (problem, mut service) = flow.finish(page(block_size));
    let mut kernel = Kernel::new(&problem, &mut service);
    let solution = ExactSolver::new(CssObjective::default()).solve(&mut kernel);
    let fills = kernel
        .realize(&solution)
        .expect("the solution of the exact solver is valid");
    fills
        .iter()
        .map(|fill| {
            let placed = kernel.floats(fill.placed).to_vec();
            let end = kernel.position(fill.end).item();
            (placed, fill.floats_used, end)
        })
        .collect()
}

#[test]
fn a_float_that_fits_takes_room_on_the_page_where_it_is_called_for() {
    let mut flow = GalleyFlow::new();
    flow.content(30.0).float(20.0, FloatSide::Top).content(30.0);
    let (problem, mut service) = flow.finish(page(100.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let fills = kernel.candidates(&start).to_vec();
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].used, 80.0);
    assert_eq!(fills[0].floats_used, 20.0);
    assert_eq!(&*kernel.floats(fills[0].placed), &[1]);
    assert_eq!(fills[0].carry, FloatList::NONE);
    assert!(!fills[0].overflow);
}

#[test]
fn the_text_that_follows_a_float_has_the_room_that_the_float_leaves() {
    // the float takes room from the second box, too: it does not fit next to it
    let mut flow = GalleyFlow::new();
    flow.content(30.0)
        .float(40.0, FloatSide::Bottom)
        .break_(ALLOWED)
        .content(40.0)
        .break_(ALLOWED)
        .content(40.0);
    let (problem, mut service) = flow.finish(page(100.0));
    let mut kernel = Kernel::new(&problem, &mut service);
    let start = kernel.first_page();
    let used: Vec<f32> = kernel
        .candidates(&start)
        .to_vec()
        .iter()
        .map(|fill| fill.used)
        .collect();
    // (the page can end at both breaks, and it is full with the second box and the float)
    assert_eq!(
        used,
        [70.0, 110.0]
            .iter()
            .copied()
            .take_while(|&used| used <= 100.0)
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_float_that_does_not_fit_waits_for_the_next_page_and_the_text_goes_on() {
    let mut flow = GalleyFlow::new();
    // items: 0 box, 1 float, 2 break, 3 box, 4 break, 5 box
    flow.content(60.0)
        .float(50.0, FloatSide::Top)
        .break_(BreakKind::Forced)
        .content(40.0)
        .break_(BreakKind::Forced)
        .content(30.0);
    let pages = solve_floats(flow, 100.0);
    // the float is on the second page, in front of the text that is there
    assert_eq!(
        pages,
        [(vec![], 0.0, 3), (vec![1], 50.0, 5), (vec![], 0.0, 6)]
    );
}

#[test]
fn floats_keep_their_order() {
    let mut flow = GalleyFlow::new();
    // the second float would fit on the first page, but the first one waits
    flow.content(60.0)
        .float(50.0, FloatSide::Top)
        .float(10.0, FloatSide::Top)
        .break_(BreakKind::Forced)
        .content(10.0);
    let pages = solve_floats(flow, 100.0);
    assert_eq!(pages, [(vec![], 0.0, 4), (vec![1, 2], 60.0, 5)]);
}

#[test]
fn a_float_that_is_too_big_to_share_a_page_with_text_gets_a_page_of_its_own() {
    let mut flow = GalleyFlow::new();
    // 90 is more than the part of the page that floats take next to text
    flow.content(10.0)
        .float(90.0, FloatSide::Top)
        .break_(BreakKind::Forced)
        .content(10.0);
    let pages = solve_floats(flow, 100.0);
    // the page of floats ends where it starts: in front of the second box
    assert_eq!(
        pages,
        [(vec![], 0.0, 3), (vec![1], 90.0, 3), (vec![], 0.0, 4)]
    );
}

#[test]
fn floats_that_wait_at_the_end_of_the_document_get_pages() {
    let mut flow = GalleyFlow::new();
    flow.content(60.0)
        .float(50.0, FloatSide::Top)
        .float(50.0, FloatSide::Bottom);
    let pages = solve_floats(flow, 100.0);
    // (both are too big for the page with the text, and together they fill one page)
    assert_eq!(pages, [(vec![], 0.0, 3), (vec![1, 2], 100.0, 3)]);
}

#[test]
fn a_float_is_placed_on_the_page_where_the_solver_ends_the_page_before_it() {
    // with a break in front of the float the page that has it is the next one, and the text
    // that comes before it need not leave room for it
    let mut flow = GalleyFlow::new();
    flow.content(80.0)
        .break_(ALLOWED)
        .float(30.0, FloatSide::Top)
        .content(60.0);
    let pages = solve_floats(flow, 100.0);
    assert_eq!(pages, [(vec![], 0.0, 2), (vec![2], 30.0, 4)]);
}

#[test]
fn a_page_that_ends_in_a_hyphen_costs_room_where_its_limit_is_about_it() {
    use crate::HyphenLimit;
    let fill = PageFill {
        end: BreakToken(1),
        spec: PageSpec {
            inline_size: 0.0,
            block_size: 100.0,
        },
        kind: PageKind::Left,
        index: 0,
        used: 100.0,
        end_kind: ALLOWED,
        orphan_violation: false,
        widow_violation: false,
        overflow: false,
        hyphen_end: HyphenLimit::None,
        hyphen_extent: 20.0,
        line_demerits: 0.0,
        line_extent: 0.0,
        choices: ChoiceId::NONE,
        floats_used: 0.0,
        footnote_policy_violations: 0,
        footnote_start_delay: 0,
        footnote_penalty: 0,
        repeated: 0.0,
        placed: FloatList::NONE,
        carry: FloatList::NONE,
    };
    let ltr = CssObjective::default();
    let rtl = CssObjective {
        rtl: true,
        ..CssObjective::default()
    };
    let free = ltr.page_cost(&fill, false).unwrap();
    assert_eq!(free.slack, 0);
    // `HYPHEN_END_LINES` lines of 20 px
    let costly = CssCost {
        slack: CssCost::slack_of(CssObjective::HYPHEN_END_LINES * 20.0),
        ..free
    };
    let ending = |limit, kind| PageFill {
        hyphen_end: limit,
        kind,
        ..fill
    };
    // no limit, no cost
    assert_eq!(
        ltr.page_cost(&ending(HyphenLimit::None, PageKind::Left), false),
        Some(free)
    );
    // the page and column limits are about every page
    for kind in [PageKind::First, PageKind::Left, PageKind::Right] {
        assert_eq!(
            ltr.page_cost(&ending(HyphenLimit::Page, kind), false),
            Some(costly),
            "{kind:?}"
        );
        assert_eq!(
            ltr.page_cost(&ending(HyphenLimit::Column, kind), false),
            Some(costly),
            "{kind:?}"
        );
    }
    // the spread limit is about the pages at the end of a spread: the right pages and the first
    // page, which is alone, and in a document from right to left the left pages
    assert_eq!(
        ltr.page_cost(&ending(HyphenLimit::Spread, PageKind::Left), false),
        Some(free)
    );
    assert_eq!(
        ltr.page_cost(&ending(HyphenLimit::Spread, PageKind::Right), false),
        Some(costly)
    );
    assert_eq!(
        ltr.page_cost(&ending(HyphenLimit::Spread, PageKind::First), false),
        Some(costly)
    );
    assert_eq!(
        rtl.page_cost(&ending(HyphenLimit::Spread, PageKind::Left), false),
        Some(costly)
    );
    assert_eq!(
        rtl.page_cost(&ending(HyphenLimit::Spread, PageKind::Right), false),
        Some(free)
    );
    // ending a line early (20 px of room) is cheaper than the hyphen
    assert!(CssCost::slack_of(20.0) < costly.slack);
    // a column is taller by the room, but only if the limit is about columns
    let column = |limit| {
        ColumnCost::of(
            &PageFill {
                used: 50.0,
                ..ending(limit, PageKind::Left)
            },
            CssObjective::LINE_TOLERANCE,
        )
        .height
    };
    assert_eq!(column(HyphenLimit::None), 50.0);
    assert_eq!(column(HyphenLimit::Page), 50.0);
    assert_eq!(column(HyphenLimit::Spread), 50.0);
    assert_eq!(
        column(HyphenLimit::Column),
        50.0 + CssObjective::HYPHEN_END_LINES * 20.0
    );
}

#[test]
fn only_the_last_column_of_a_fragment_is_at_the_end_of_a_page() {
    use crate::HyphenLimit;
    let fill = |limit, index| PageFill {
        hyphen_end: limit,
        index,
        // (a column of a fragment is a page of any kind: the first one is a `First` page)
        kind: if index == 0 {
            PageKind::First
        } else {
            PageKind::Left
        },
        hyphen_extent: 20.0,
        ..PageFill {
            end: BreakToken(1),
            spec: PageSpec {
                inline_size: 0.0,
                block_size: 100.0,
            },
            kind: PageKind::Left,
            index: 0,
            used: 100.0,
            end_kind: ALLOWED,
            orphan_violation: false,
            widow_violation: false,
            overflow: false,
            hyphen_end: HyphenLimit::None,
            hyphen_extent: 0.0,
            line_demerits: 0.0,
            line_extent: 0.0,
            choices: ChoiceId::NONE,
            floats_used: 0.0,
            footnote_policy_violations: 0,
            footnote_start_delay: 0,
            footnote_penalty: 0,
            repeated: 0.0,
            placed: FloatList::NONE,
            carry: FloatList::NONE,
        }
    };
    let room = |objective: &CssObjective, limit, index| objective.hyphen_room(&fill(limit, index));
    let line = CssObjective::HYPHEN_END_LINES * 20.0;
    // three columns
    let columns = CssObjective {
        columns: Some(3),
        ..CssObjective::default()
    };
    for index in 0..3 {
        assert_eq!(room(&columns, HyphenLimit::None, index), 0.0);
        // a column break is the one that `column` is about
        assert_eq!(
            room(&columns, HyphenLimit::Column, index),
            line,
            "column, column {index}"
        );
    }
    // the page and the spread are about the end of the last column, which is the end of the page
    for limit in [HyphenLimit::Page, HyphenLimit::Spread] {
        assert_eq!(room(&columns, limit, 0), 0.0, "{limit:?}");
        assert_eq!(room(&columns, limit, 1), 0.0, "{limit:?}");
        assert_eq!(room(&columns, limit, 2), line, "{limit:?}");
    }
    // pages that are not columns: the limit of the page is about every page, and the number is
    // not what tells which one is at the end
    let pages = CssObjective::default();
    for index in 0..3 {
        assert_eq!(room(&pages, HyphenLimit::Page, index), line);
    }
}

/// The heights (in lines of 10) of the columns of a fragment in 2 or 3 columns of 10 lines, for a
/// paragraph of 60 lines in which the lines `marks` (counted from 0) end in a hyphen with `limit`.
fn hyphenated_columns(limit: crate::HyphenLimit, columns: usize, marks: &[u32]) -> Vec<u32> {
    let mut inner = GalleyFlow::new();
    let limits: Vec<_> = (0..60)
        .map(|line| {
            if marks.contains(&line) {
                limit
            } else {
                crate::HyphenLimit::None
            }
        })
        .collect();
    inner.hyphenated_paragraph(&[10.0; 60], &limits, 1, 1);
    let (problem, mut service) = inner.finish(page(100.0));
    let mut plan = FragmentPlan::default();
    plan_fragment(
        &mut service,
        &problem.items,
        columns,
        300.0,
        None,
        100.0,
        0.0,
        ColumnFill::Auto,
        Variants::default(),
        &mut plan,
    );
    assert_eq!(plan.columns.len(), columns);
    plan.used
        .iter()
        .map(|&used| (used / 10.0).round() as u32)
        .collect()
}

#[test]
fn a_column_that_ends_in_a_hyphen_is_shortened_by_the_limit_that_is_about_columns() {
    use crate::HyphenLimit;
    // nothing is avoided without a limit: the columns are full
    assert_eq!(hyphenated_columns(HyphenLimit::None, 2, &[9, 19]), [10, 10]);
    // `column` is about every column break (and `always` is the same for the columns): the first
    // column is a line short, and the second begins with the line after it
    assert_eq!(hyphenated_columns(HyphenLimit::Column, 2, &[9]), [9, 10]);
    assert_eq!(
        hyphenated_columns(HyphenLimit::Column, 3, &[9, 19]),
        [9, 10, 10]
    );
}

#[test]
fn the_end_of_a_column_that_is_not_the_last_is_not_the_end_of_a_page() {
    use crate::HyphenLimit;
    // the break between the columns is not a page break: the first columns stay full
    for limit in [HyphenLimit::Page, HyphenLimit::Spread] {
        assert_eq!(hyphenated_columns(limit, 2, &[9]), [10, 10], "{limit:?}");
        assert_eq!(
            hyphenated_columns(limit, 3, &[9, 19]),
            [10, 10, 10],
            "{limit:?}"
        );
    }
}

#[test]
fn the_end_of_the_last_column_is_the_end_of_the_page_for_the_page_and_the_spread() {
    use crate::HyphenLimit;
    for limit in [HyphenLimit::Page, HyphenLimit::Spread, HyphenLimit::Column] {
        // the lines that end the last column of 2 and of 3 columns end in a hyphen: a column is a
        // line shorter, or more
        let two: u32 = hyphenated_columns(limit, 2, &[19]).iter().sum();
        assert!(two < 20, "{limit:?}: {two} lines");
        let three: u32 = hyphenated_columns(limit, 3, &[29]).iter().sum();
        assert!(three < 30, "{limit:?}: {three} lines");
    }
}
