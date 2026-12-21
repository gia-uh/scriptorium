//! A port of the subset of web-platform-tests' `check-layout-th.js` that umbruch can evaluate.
//!
//! WPT layout tests annotate elements with `data-expected-*` attributes. After layout, every
//! annotated element is compared against the box umbruch computed for it.

use specs::{World, WorldExt};

use crate::layout::components::{Decoration, LayoutEntity, PageGeometry, Position};
use crate::layout::construct::AssignLayoutEntity;
use crate::parser::ParsedData;
use crate::style::properties::computed::PositionSpec;
use crate::tree::{DomRef, TreeLinked};

/// Tolerance used by `assert_tolerance` in check-layout-th.js.
const TOLERANCE: f32 = 1.0;

/// Attributes of check-layout-th.js that we know about but cannot evaluate yet. A test that uses
/// one of them is reported as unsupported instead of silently passing.
const UNSUPPORTED: &[&str] = &[
    "data-total-x",
    "data-total-y",
    "data-expected-scroll-width",
    "data-expected-scroll-height",
    "data-expected-display",
];

#[derive(Debug, Default)]
pub struct CheckReport {
    /// Number of individual expectations that were evaluated.
    pub checked: usize,
    pub failures: Vec<String>,
    pub unsupported: Vec<String>,
}

pub fn check_layout(dom: &DomRef, world: &World) -> CheckReport {
    let mut report = CheckReport::default();
    visit(dom, world, &mut report, &mut Vec::new());
    report
}

/// The border box of the node's layout box as `(x, y, width, height)`.
fn border_box(entity: specs::Entity, world: &World) -> Option<(f32, f32, f32, f32)> {
    let pos = world.read_storage::<Position>().get(entity).copied()?;
    let deco = world
        .read_storage::<Decoration>()
        .get(entity)
        .copied()
        .unwrap_or_default();
    Some((
        pos.x.to_px() - deco.padding.left.to_px() - deco.border.left.to_px(),
        pos.y.to_px() - deco.padding.top.to_px() - deco.border.top.to_px(),
        pos.width.to_px()
            + deco.padding.left.to_px()
            + deco.padding.right.to_px()
            + deco.border.left.to_px()
            + deco.border.right.to_px(),
        pos.height.to_px()
            + deco.padding.top.to_px()
            + deco.padding.bottom.to_px()
            + deco.border.top.to_px()
            + deco.border.bottom.to_px(),
    ))
}

/// The distance of the border box of `node` from its `offsetParent` like `offsetLeft` and
/// `offsetTop` report it.
///
/// The offset parent is the nearest ancestor that is positioned. Without one the offset is
/// relative to the origin of the initial containing block, the content area of the first page.
fn offset(node: &DomRef, world: &World) -> Option<(f32, f32)> {
    let entity = node.layout_entity().map(|LayoutEntity(e)| e)?;
    let (x, y, _, _) = border_box(entity, world)?;

    let mut ancestor = node.parent();
    while let Some(parent) = ancestor {
        let positioned = crate::tree::NodeData::style(&parent)
            .map_or(false, |style| style.box_.position != PositionSpec::Static);
        if positioned {
            if let Some(parent_entity) = parent.layout_entity().map(|LayoutEntity(e)| e) {
                let pos = world
                    .read_storage::<Position>()
                    .get(parent_entity)
                    .copied()?;
                let deco = world
                    .read_storage::<Decoration>()
                    .get(parent_entity)
                    .copied()
                    .unwrap_or_default();
                // the offset is relative to the padding edge of the offset parent
                let padding_edge_x = pos.x.to_px() - deco.padding.left.to_px();
                let padding_edge_y = pos.y.to_px() - deco.padding.top.to_px();
                return Some((x - padding_edge_x, y - padding_edge_y));
            }
        }
        ancestor = parent.parent();
    }

    let geometry = world
        .try_fetch::<PageGeometry>()
        .map(|g| *g)
        .unwrap_or_default();
    Some((
        x - geometry.margin.left.to_px(),
        y - geometry.margin.top.to_px(),
    ))
}

/// Whether the element is an inline box that is not a replaced element: its `clientWidth` and
/// `clientHeight` are zero.
fn is_plain_inline(node: &DomRef, tag: &str) -> bool {
    const REPLACED: &[&str] = &[
        "img", "svg", "canvas", "video", "audio", "iframe", "object", "embed", "input", "select",
        "textarea", "button", "math", "meter", "progress",
    ];
    !REPLACED.contains(&tag)
        && crate::tree::NodeData::style(node).is_some_and(|style| {
            style.box_.display == crate::style::properties::specified::Display::Inline
        })
}

fn visit(node: &DomRef, world: &World, report: &mut CheckReport, path: &mut Vec<String>) {
    if let ParsedData::Element(element) = &node.html_data {
        path.push(element.name.local.to_string());
        check_element(node, element, world, report, &path.join(" > "));
        for child in TreeLinked::children(node) {
            visit(&child, world, report, path);
        }
        path.pop();
    } else {
        for child in TreeLinked::children(node) {
            visit(&child, world, report, path);
        }
    }
}

fn check_element(
    node: &DomRef,
    element: &crate::parser::ElementData,
    world: &World,
    report: &mut CheckReport,
    path: &str,
) {
    let attrs: Vec<(String, String)> = element
        .attributes
        .borrow()
        .iter()
        .map(|(name, attr)| (name.local.to_string(), attr.value.to_string()))
        .filter(|(name, _)| {
            name.starts_with("data-expected-")
                || name.starts_with("data-offset-")
                || name.starts_with("data-total-")
        })
        .collect();
    if attrs.is_empty() {
        return;
    }

    let entity = node.layout_entity().map(|LayoutEntity(e)| e);
    let boxes = entity.and_then(|e| {
        let pos = world.read_storage::<Position>().get(e).copied()?;
        let deco = world
            .read_storage::<Decoration>()
            .get(e)
            .copied()
            .unwrap_or_default();
        Some((pos, deco))
    });

    for (name, value) in attrs {
        if UNSUPPORTED.contains(&name.as_str()) {
            report.unsupported.push(format!("{}: {}", path, name));
            continue;
        }
        let expected: f32 = match value.trim().parse() {
            Ok(v) => v,
            Err(_) => {
                // (a keyword, such as `default` for the size that a control has by default)
                report
                    .unsupported
                    .push(format!("{}: {}=\"{}\" is not a number", path, name, value));
                continue;
            }
        };
        let client = matches!(
            name.as_str(),
            "data-expected-client-width" | "data-expected-client-height"
        );
        if client && is_plain_inline(node, &element.name.local) {
            // (an inline box has no box of its own here)
            report.checked += 1;
            if expected.abs() >= TOLERANCE {
                report.failures.push(format!(
                    "{}: {} expected {} but got 0",
                    path, name, expected
                ));
            }
            continue;
        }
        let (pos, deco) = match &boxes {
            Some(b) => *b,
            None => {
                report
                    .failures
                    .push(format!("{}: {} but element has no layout box", path, name));
                continue;
            }
        };
        let actual = match name.as_str() {
            "data-offset-x" | "data-offset-y" => match offset(node, world) {
                Some((x, y)) => {
                    if name == "data-offset-x" {
                        x
                    } else {
                        y
                    }
                }
                None => {
                    report
                        .failures
                        .push(format!("{}: {} but element has no layout box", path, name));
                    continue;
                }
            },
            // offsetWidth/offsetHeight are border-box sizes
            "data-expected-width" | "data-expected-bounding-client-rect-width" => {
                pos.width.to_px()
                    + deco.padding.left.to_px()
                    + deco.padding.right.to_px()
                    + deco.border.left.to_px()
                    + deco.border.right.to_px()
            }
            "data-expected-height" | "data-expected-bounding-client-rect-height" => {
                pos.height.to_px()
                    + deco.padding.top.to_px()
                    + deco.padding.bottom.to_px()
                    + deco.border.top.to_px()
                    + deco.border.bottom.to_px()
            }
            // clientWidth/clientHeight: the padding box (there are no scrollbars), zero for an
            // inline box, which browsers do not report for replaced elements
            "data-expected-client-width" | "data-expected-client-height" => {
                if name == "data-expected-client-width" {
                    pos.width.to_px() + deco.padding.left.to_px() + deco.padding.right.to_px()
                } else {
                    pos.height.to_px() + deco.padding.top.to_px() + deco.padding.bottom.to_px()
                }
            }
            "data-expected-padding-top" => deco.padding.top.to_px(),
            "data-expected-padding-bottom" => deco.padding.bottom.to_px(),
            "data-expected-padding-left" => deco.padding.left.to_px(),
            "data-expected-padding-right" => deco.padding.right.to_px(),
            "data-expected-margin-top" => deco.margin.top.to_px(),
            "data-expected-margin-bottom" => deco.margin.bottom.to_px(),
            "data-expected-margin-left" => deco.margin.left.to_px(),
            "data-expected-margin-right" => deco.margin.right.to_px(),
            other => {
                report.unsupported.push(format!("{}: {}", path, other));
                continue;
            }
        };
        report.checked += 1;
        if (actual - expected).abs() >= TOLERANCE {
            report.failures.push(format!(
                "{}: {} expected {} but got {}",
                path, name, expected, actual
            ));
        }
    }
}
