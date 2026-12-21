//! Pagination: the choice of page breaks.
//!
//! The crate does not know the ECS, fonts or Taffy. The content that is split across pages is
//! given as a flat flow of [`Item`]s. The [`Kernel`] knows the rules of fragmentation (which breaks
//! are legal, what is discarded at the edge of a page, how orphans and widows are counted) and
//! enumerates the pages that can start at a [`BreakToken`]. A [`Solver`] chooses among these
//! pages with the help of an [`Objective`]. A [`LayoutService`] answers the kernel's questions
//! about sizes. See `docs/pagination.md` for the design.
//!
//! [`paragraph`] holds the line breaker.

mod columns;
mod flow;
mod graph;
mod kernel;
pub mod paragraph;
mod service;
mod solver;
mod store;
mod token;

pub use columns::{ColumnFill, FragmentPlan, plan_fragment};
pub use flow::{
    BoxRef, BreakKind, BreakLevel, FloatSide, FootnoteArea, Item, ItemId, NodeRef, PageKind,
    PageSpec, PageTable, ParId, Problem, Repeat, Variants,
};
pub use graph::{
    Graph, PageEdge, PageGraph, PageKey, PageRank, Path, PathSearch, SearchOf, shortest_path,
    shortest_path_in,
};
pub use kernel::{
    Choice, ChoiceId, FloatList, Invalid, Kernel, PageFill, PageFragment, PageStart, Solution,
    WalkStats, Workspace,
};
pub use service::{
    ContainerFloat, FootnoteCall, FootnoteFragment, FootnotePart, FootnotePolicy, Fragment,
    GalleyFlow, GalleyService, LayoutService,
};
pub use service::{HyphenLimit, ParLine};
pub use solver::{
    ColumnCost, CssCost, CssObjective, ExactSolver, FullestFirst, Objective, Solver, TallestColumn,
    balance, balance_into,
};
pub use store::Jagged;
pub use token::{BreakToken, ContainerCut, Cut, Position};

#[cfg(test)]
mod tests;
