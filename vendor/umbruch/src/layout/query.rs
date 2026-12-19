//! Finding elements of a laid out document by CSS selector, and where they were placed.
//!
//! This is the general form of looking an element up by `id` ([`dump::element_boxes`]): the
//! selector can be anything that a style sheet can select with (an attribute selector for a
//! `data-` attribute that the document carries for the caller, a class, a structure), the
//! elements come back in document order, and an element that was split by a page, column or line
//! break comes back with every one of its fragments, not just the first.
//!
//! [`dump::element_boxes`]: super::dump::element_boxes

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use specs::Entity;

use super::components::LayoutEntity;
use super::construct::AssignLayoutEntity;
use super::fragments::{Fragment, FragmentKind, FragmentTree};
use crate::parser::ParsedData;
use crate::style::parse::QuerySelectors;
use crate::tree::{DomRef, TreeLinked};

/// What a query asks for besides the elements that match.
#[derive(Debug, Default, Clone)]
pub struct QueryOptions {
    /// The attributes whose values are returned for every match (the absent ones are left out).
    pub attributes: Vec<String>,
    /// Also return the line boxes of the text that an element has itself.
    pub lines: bool,
}

/// The elements that match `selector`, in document order, as JSON:
///
/// ```json
/// { "tag": "p", "attributes": { "data-line": "12" },
///   "fragments": [ { "kind": "box", "page": 0, "x": 20, "y": 93.4, "width": 260, "height": 86.6,
///                    "continuation": false }, ... ],
///   "lines": [ { "page": 0, "x": 20, "y": 93.4, "width": 260, "height": 14.4 }, ... ] }
/// ```
///
/// Positions are in CSS pixels from the top left of the page. `fragments` are the places that the
/// element's boxes were put (`box`, or `inline_box` for an inline box that is placed after pagination), in layout order: a block
/// that is split across pages has one on each, the later ones with `continuation: true`. An
/// element without a box of its own matches with no fragments: one that is not displayed
/// (`display: none`), and a plain inline element (`em`, `a`), which is only text in the lines of its
/// paragraph (an `inline-block` or an image does have a box, like a block). `lines` is
/// only there if asked for, and holds the lines of the text that the element itself has.
pub fn query_elements(
    dom: &DomRef,
    world: &specs::World,
    selector: &str,
    options: &QueryOptions,
) -> Result<Vec<Value>, String> {
    let selectors = QuerySelectors::parse(selector)?;
    let tree = world.try_fetch::<FragmentTree>();
    let mut by_source: HashMap<Entity, Vec<&Fragment>> = HashMap::new();
    if let Some(tree) = &tree {
        for fragment in tree.all() {
            if let Some(source) = fragment.source {
                by_source.entry(source).or_default().push(fragment);
            }
        }
    }

    let mut found = Vec::new();
    walk(dom, &selectors, options, &by_source, &mut found);
    Ok(found)
}

fn walk(
    node: &DomRef,
    selectors: &QuerySelectors,
    options: &QueryOptions,
    by_source: &HashMap<Entity, Vec<&Fragment>>,
    found: &mut Vec<Value>,
) {
    if let ParsedData::Element(element) = &node.html_data {
        if let Some(element_ref) = node.clone().into_element_ref() {
            if selectors.matches(&element_ref) {
                let attributes: Map<String, Value> = {
                    let attributes = element.attributes.borrow();
                    options
                        .attributes
                        .iter()
                        .filter_map(|name| {
                            attributes
                                .iter()
                                .find(|(qname, _)| &*qname.local == name.as_str())
                                .map(|(_, attribute)| (name.clone(), json!(&*attribute.value)))
                        })
                        .collect()
                };
                let fragments = node
                    .layout_entity()
                    .and_then(|LayoutEntity(entity)| by_source.get(&entity))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let mut result = json!({
                    "tag": &*element.name.local,
                    "attributes": attributes,
                    "fragments": fragments.iter().filter_map(|f| boxed(f)).collect::<Vec<_>>(),
                });
                if options.lines {
                    result["lines"] =
                        Value::Array(fragments.iter().filter_map(|f| line(f)).collect());
                }
                found.push(result);
            }
        }
    }
    for child in TreeLinked::children(node) {
        walk(&child, selectors, options, by_source, found);
    }
}

fn place(fragment: &Fragment) -> Option<Value> {
    let position = fragment.position?;
    Some(json!({
        "page": fragment.page,
        "x": position.x.to_px(), "y": position.y.to_px(),
        "width": position.width.to_px(), "height": position.height.to_px(),
    }))
}

fn boxed(fragment: &Fragment) -> Option<Value> {
    let (kind, continuation) = match fragment.kind {
        FragmentKind::Box { continuation, .. } => ("box", continuation),
        FragmentKind::InlineBox => ("inline_box", false),
        _ => return None,
    };
    let mut place = place(fragment)?;
    place["kind"] = json!(kind);
    place["continuation"] = json!(continuation);
    Some(place)
}

fn line(fragment: &Fragment) -> Option<Value> {
    matches!(fragment.kind, FragmentKind::Line)
        .then(|| place(fragment))
        .flatten()
}
