//! Pagination as a search in a graph.
//!
//! The ways to paginate a document are the paths from the start of the document to its end in a
//! graph. A node is a place where a page can start, with everything about the path that led there
//! that the pages that follow depend on (the kind of the page, its number if the number of pages
//! is limited), and nothing else. An edge is a page, from the place where it starts to a place
//! where it can end. The graph is a DAG, and it is never built as a whole: the edges of a node
//! are made when the search gets to it ([`Graph::edges`]).
//!
//! The edges carry facts (the [`PageFill`] of a page), and the cost of a path is made from the
//! facts by an [`Objective`](crate::Objective), so that the graph and the costs can be changed
//! independently.
//!
//! [`shortest_path`] finds the cheapest path by taking the nodes in the order of the flow, so
//! that by the time a node is taken its cost is final. It is the exact search of the least-weight
//! subsequence problem, and it is the only one that is written for a graph; the policies that
//! choose among the edges of a node (greedy, beam search, a learned one) are written against
//! the same trait.

use crate::PageKind;
use crate::kernel::{Kernel, PageFill, PageStart};
use crate::token::BreakToken;
use rustc_hash::FxHashMap as HashMap;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::hash::Hash;

/// A graph that is searched for the cheapest path from its start to one of its ends.
pub trait Graph {
    /// A place in the graph: all that is needed to make the edges that leave it.
    type Node: Clone;
    /// A step from a node to the next: the facts that its cost is made from.
    type Edge;
    /// What identifies a node in a search. Nodes with the same key have the same future, so
    /// only the cheapest way to one of them is kept.
    type Key: Copy + Eq + Hash;
    /// The order in which the nodes are taken: every edge goes to a node of a greater rank than
    /// the node it leaves.
    type Rank: Ord;

    fn start(&mut self) -> Self::Node;
    fn key(&mut self, node: &Self::Node) -> Self::Key;
    fn rank(&mut self, key: Self::Key) -> Self::Rank;
    /// Whether a path can end at the node.
    fn is_end(&mut self, node: &Self::Node) -> bool;
    /// The edges that leave a node, with the node that each of them goes to. They are in a fixed
    /// order, which decides between paths of the same cost that are found first.
    /// They are added to `out`.
    fn edges(&mut self, node: &Self::Node, out: &mut Vec<(Self::Edge, Self::Node)>);
}

/// The nodes of a path from the start to the node where it ends, the node where it ends, and the
/// edges that it takes.
#[derive(Debug, Clone)]
pub struct Path<N, E> {
    /// The nodes that an edge leaves, from the start on. The end is not among them.
    pub nodes: Vec<N>,
    /// The edges: `edges[i]` leaves `nodes[i]`.
    pub edges: Vec<E>,
    pub end: N,
}

/// A node that a search has found a way to, and the cheapest way so far.
struct Entry<K, N, E, C> {
    key: K,
    cost: C,
    /// The entry of the node in front.
    previous: Option<u32>,
    node: N,
    /// The edge that led to the node.
    edge: Option<E>,
    /// Whether the node was taken from the queue: its cost is final.
    done: bool,
}

/// The buffers of a search for the cheapest path ([`shortest_path_in`]), which a caller keeps for
/// the next search, and the path that the last one found. `K`, `N`, `E` and `R` are the key, the
/// node, the edge and the rank of the graph, and `C` is the cost.
pub struct PathSearch<K, N, E, R, C> {
    index: HashMap<K, u32>,
    entries: Vec<Entry<K, N, E, C>>,
    /// The entries to take, by their rank.
    queue: BinaryHeap<Reverse<(R, u32)>>,
    ends: Vec<u32>,
    edges: Vec<(E, N)>,
    path_nodes: Vec<N>,
    path_edges: Vec<E>,
    path_end: Option<N>,
}

impl<K, N, E, R: Ord, C> Default for PathSearch<K, N, E, R, C> {
    fn default() -> Self {
        PathSearch {
            index: HashMap::default(),
            entries: Vec::new(),
            queue: BinaryHeap::new(),
            ends: Vec::new(),
            edges: Vec::new(),
            path_nodes: Vec::new(),
            path_edges: Vec::new(),
            path_end: None,
        }
    }
}

impl<K, N, E, R: Ord, C> PathSearch<K, N, E, R, C> {
    /// The nodes of the path that the last search found, from the start on, that an edge leaves.
    pub fn nodes(&self) -> &[N] {
        &self.path_nodes
    }

    /// The edges of the path: `edges()[i]` leaves `nodes()[i]`.
    pub fn edges(&self) -> &[E] {
        &self.path_edges
    }

    /// The node where the path ends, if the search found one.
    pub fn end(&self) -> Option<&N> {
        self.path_end.as_ref()
    }

    fn clear(&mut self) {
        self.index.clear();
        self.entries.clear();
        self.queue.clear();
        self.ends.clear();
        self.edges.clear();
        self.path_nodes.clear();
        self.path_edges.clear();
        self.path_end = None;
    }
}

/// The buffers of a search in a graph.
pub type SearchOf<G, C> =
    PathSearch<<G as Graph>::Key, <G as Graph>::Node, <G as Graph>::Edge, <G as Graph>::Rank, C>;

/// The cheapest path from the start of the graph to one of its ends.
///
/// `weigh` gives the cost of an edge, or `None` if it cannot be taken. `combine` adds the cost of
/// an edge to the cost of the path in front of it. It must not make a cost better when the cost
/// of the path in front or of the edge gets worse (as the sum of non-negative costs and the
/// maximum do), or a prefix of a cheapest path would not be a cheapest path.
///
/// Where two paths cost the same, the one whose last node starts earlier wins, and where those are
/// the same, the one whose node before it starts earlier, and so on.
pub fn shortest_path<G, C>(
    graph: &mut G,
    zero: C,
    weigh: &mut dyn FnMut(&G::Edge) -> Option<C>,
    combine: &mut dyn FnMut(&C, &C, &G::Edge) -> C,
) -> Option<Path<G::Node, G::Edge>>
where
    G: Graph,
    G::Edge: Clone,
    C: Clone + PartialOrd,
{
    let mut search = SearchOf::<G, C>::default();
    if !shortest_path_in(graph, &mut search, zero, weigh, combine) {
        return None;
    }
    Some(Path {
        nodes: search.path_nodes,
        edges: search.path_edges,
        end: search.path_end?,
    })
}

/// Like [`shortest_path`], in the buffers `search`, where the path is, too, if there is one
/// (`true`).
pub fn shortest_path_in<G, C>(
    graph: &mut G,
    search: &mut SearchOf<G, C>,
    zero: C,
    weigh: &mut dyn FnMut(&G::Edge) -> Option<C>,
    combine: &mut dyn FnMut(&C, &C, &G::Edge) -> C,
) -> bool
where
    G: Graph,
    G::Edge: Clone,
    C: Clone + PartialOrd,
{
    search.clear();
    let PathSearch {
        index,
        entries,
        queue,
        ends,
        edges,
        path_nodes,
        path_edges,
        path_end,
    } = search;
    let start = graph.start();
    let start_key = graph.key(&start);
    index.insert(start_key, 0);
    entries.push(Entry {
        key: start_key,
        cost: zero,
        previous: None,
        node: start,
        edge: None,
        done: false,
    });
    // The nodes are taken in the order of the flow: all edges that end at a node leave an earlier
    // one, so by the time a node is taken from the queue its cost is final. (A node that gets a
    // cheaper way is queued again, and taken once.)
    queue.push(Reverse((graph.rank(start_key), 0)));
    while let Some(Reverse((_, at))) = queue.pop() {
        let entry = &mut entries[at as usize];
        if entry.done {
            continue;
        }
        entry.done = true;
        let node = entry.node.clone();
        if graph.is_end(&node) {
            ends.push(at);
            continue;
        }
        let cost_so_far = entries[at as usize].cost.clone();
        edges.clear();
        graph.edges(&node, edges);
        for (edge, next) in edges.drain(..) {
            let Some(page) = weigh(&edge) else {
                continue;
            };
            let cost = combine(&cost_so_far, &page, &edge);
            // (a cost that is not comparable, as NaN is, cannot be better than anything)
            if cost.partial_cmp(&cost).is_none() {
                continue;
            }
            let next_key = graph.key(&next);
            let entry = Entry {
                key: next_key,
                cost,
                previous: Some(at),
                node: next,
                edge: Some(edge),
                done: false,
            };
            let slot = match index.get(&next_key) {
                Some(&slot) if entry.cost < entries[slot as usize].cost => {
                    entries[slot as usize] = entry;
                    slot
                }
                Some(_) => continue,
                None => {
                    let slot = entries.len() as u32;
                    index.insert(next_key, slot);
                    entries.push(entry);
                    slot
                }
            };
            queue.push(Reverse((graph.rank(next_key), slot)));
        }
    }
    let mut cheapest: Option<&C> = None;
    for &end in ends.iter() {
        let cost = &entries[end as usize].cost;
        if cheapest.is_none_or(|best| cost < best) {
            cheapest = Some(cost);
        }
    }
    let Some(cheapest) = cheapest else {
        return false;
    };
    // Among the cheapest ways, the one with the earlier start of the last page wins, and where
    // those are the same, the one with the earlier start of the page before it, and so on.
    let mut best: Option<u32> = None;
    for &end in ends
        .iter()
        .filter(|&&end| entries[end as usize].cost == *cheapest)
    {
        if best.is_none_or(|best| earlier(graph, entries, end, best)) {
            best = Some(end);
        }
    }
    let Some(end) = best else {
        return false;
    };
    // the nodes in front of the end, and the edges that led to the nodes after the first and to
    // the end
    let mut at = Some(end);
    while let Some(slot) = at {
        let entry = &entries[slot as usize];
        if let Some(edge) = &entry.edge {
            path_edges.push(edge.clone());
        }
        if slot != end {
            path_nodes.push(entry.node.clone());
        }
        at = entry.previous;
    }
    path_nodes.reverse();
    path_edges.reverse();
    *path_end = Some(entries[end as usize].node.clone());
    true
}

/// Whether the way to the end `a` comes before the way to `b`: the ranks of the nodes in front of
/// them, from the last to the first, compare less, or if they are the same, the rank of `a`.
fn earlier<G: Graph, C>(
    graph: &mut G,
    entries: &[Entry<G::Key, G::Node, G::Edge, C>],
    a: u32,
    b: u32,
) -> bool {
    let (mut left, mut right) = (entries[a as usize].previous, entries[b as usize].previous);
    loop {
        match (left, right) {
            (None, None) => break,
            (None, Some(_)) => return true,
            (Some(_), None) => return false,
            (Some(l), Some(r)) => {
                let (l, r) = (&entries[l as usize], &entries[r as usize]);
                match graph.rank(l.key).cmp(&graph.rank(r.key)) {
                    Ordering::Equal => (left, right) = (l.previous, r.previous),
                    ordering => return ordering == Ordering::Less,
                }
            }
        }
    }
    graph.rank(entries[a as usize].key) < graph.rank(entries[b as usize].key)
}

/// A page of the graph of a [`Kernel`]: the facts of the page and what the cost needs to know
/// about its place.
#[derive(Debug, Clone, Copy)]
pub struct PageEdge {
    pub fill: PageFill,
    /// Whether the page is the last one of the document.
    pub last: bool,
    /// The number of the page; the first page has the number 0.
    pub index: usize,
}

/// The graph of the pages of a [`Kernel`]: the nodes are the places where a page starts, with the
/// kind of the page and its number if the number of pages is limited, and the edges are the
/// pages that [`Kernel::candidates`] lists.
pub struct PageGraph<'k, 'a> {
    kernel: &'k mut Kernel<'a>,
}

impl<'k, 'a> PageGraph<'k, 'a> {
    pub fn new(kernel: &'k mut Kernel<'a>) -> Self {
        PageGraph { kernel }
    }
}

/// The place where a page starts, its kind, and its number if the number of pages is limited:
/// the geometry of a page, and with it everything that follows, depends on nothing else about
/// the path that led to it.
pub type PageKey = (BreakToken, PageKind, u64);

/// The rank of a node of a [`PageGraph`].
pub type PageRank = ((usize, u64), usize, (usize, u64), u8, u64, u32);

impl Graph for PageGraph<'_, '_> {
    type Node = PageStart;
    type Edge = PageEdge;
    type Key = PageKey;
    type Rank = PageRank;

    fn start(&mut self) -> PageStart {
        self.kernel.first_page()
    }

    fn key(&mut self, node: &PageStart) -> PageKey {
        let (token, kind) = self.kernel.state(node);
        (token, kind, self.kernel.slot(node))
    }

    fn rank(&mut self, key: PageKey) -> Self::Rank {
        // At an unchanged body position, a page must finish a float or note, or advance the head note.
        let waiting = self.kernel.waiting_in(key.2);
        // (the token is last: places with the same order can be different tokens, which wait for
        // different floats)
        (
            self.kernel.position(key.0).order(),
            usize::MAX - waiting,
            self.kernel.note_progress(key.2),
            key.1 as u8,
            key.2,
            key.0.0,
        )
    }

    fn is_end(&mut self, node: &PageStart) -> bool {
        self.kernel.is_final(node)
    }

    fn edges(&mut self, node: &PageStart, edges: &mut Vec<(PageEdge, PageStart)>) {
        self.kernel.candidates(node);
        let kernel = &*self.kernel;
        for &fill in kernel.listed() {
            let next = kernel.next_page(node, &fill);
            let last = next.is_none();
            let next = next.unwrap_or(PageStart {
                at: fill.end,
                index: node.index + 1,
                carry: fill.carry,
            });
            edges.push((
                PageEdge {
                    fill,
                    last,
                    index: node.index,
                },
                next,
            ));
        }
    }
}
