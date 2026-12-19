use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use html5ever::tendril::TendrilSink;
use html5ever::{Attribute, QualName, ns};
use markup5ever_rcdom::{Handle, NodeData, RcDom, SerializableHandle};
use umbruch::engine::{Document, Error, LayoutResult};
use umbruch::layout::query::QueryOptions;

const EDGE_TOLERANCE: f64 = 0.5;
const COMPACT_TITLE: &str = "data-compact-slide-title";

pub(super) struct Overflow {
    pub number: usize,
    excess_height: Option<f64>,
}

/// Measure text lines as well as element boxes. Clipping is deliberate; the
/// overflow checks use the underlying geometry, before it is painted.
pub(super) fn overflows(layout: &LayoutResult) -> Result<Vec<Overflow>, Error> {
    let frames = layout.query(
        "[data-fixed-frame]",
        &QueryOptions {
            attributes: vec!["data-fixed-frame".into()],
            lines: false,
        },
    )?;
    let mut overflows = Vec::new();
    for frame in frames {
        let Some(number) = frame["attributes"]["data-fixed-frame"]
            .as_str()
            .and_then(|value| value.parse::<usize>().ok())
        else {
            continue;
        };
        let Some(bounds) = frame["fragments"]
            .as_array()
            .and_then(|boxes| boxes.first())
        else {
            continue;
        };
        let page = bounds["page"].as_u64();
        let left = bounds["x"].as_f64().unwrap_or_default();
        let right = left + bounds["width"].as_f64().unwrap_or_default();
        let top = bounds["y"].as_f64().unwrap_or_default();
        let bottom = top + bounds["height"].as_f64().unwrap_or_default();
        let children = layout.query(
            &format!("[data-fixed-frame='{number}'] *"),
            &QueryOptions {
                lines: true,
                ..QueryOptions::default()
            },
        )?;
        let mut other_edge = false;
        let mut excess_height = 0.0_f64;
        for fragment in children.iter().flat_map(|child| {
            child["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(child["fragments"].as_array().into_iter().flatten())
        }) {
            let x = fragment["x"].as_f64().unwrap_or_default();
            let y = fragment["y"].as_f64().unwrap_or_default();
            other_edge |= fragment["page"].as_u64() != page
                || x < left - EDGE_TOLERANCE
                || x + fragment["width"].as_f64().unwrap_or_default() > right + EDGE_TOLERANCE
                || y < top - EDGE_TOLERANCE;
            excess_height =
                excess_height.max(y + fragment["height"].as_f64().unwrap_or_default() - bottom);
        }
        if other_edge || excess_height > EDGE_TOLERANCE {
            overflows.push(Overflow {
                number,
                excess_height: (!other_edge).then_some(excess_height),
            });
        }
    }
    Ok(overflows)
}

struct Fit {
    source: String,
    width: f64,
    height: f64,
}

/// Try reducing an SVG's intrinsic size. Explicit CSS sizes still win. The
/// caller accepts the result only after a fresh layout verifies the fit.
pub(super) fn smaller_svgs(
    document: &Document,
    layout: &LayoutResult,
    overflows: &[Overflow],
) -> Result<Option<(Document, Vec<usize>)>, Error> {
    let mut fits = BTreeMap::new();
    for overflow in overflows {
        let Some(excess) = overflow.excess_height else {
            continue;
        };
        let images = layout.query(
            &format!("[data-fixed-frame='{}'] img[src$='.svg']", overflow.number),
            &QueryOptions {
                attributes: vec!["src".into()],
                lines: false,
            },
        )?;
        let [image] = images.as_slice() else { continue };
        let Some(source) = image["attributes"]["src"].as_str() else {
            continue;
        };
        let Some(bounds) = image["fragments"]
            .as_array()
            .and_then(|boxes| boxes.first())
        else {
            continue;
        };
        let old_height = bounds["height"].as_f64().unwrap_or_default();
        let height = old_height - excess - EDGE_TOLERANCE;
        let width = bounds["width"].as_f64().unwrap_or_default() * height / old_height;
        if height > 0.0 && width > 0.0 {
            fits.insert(
                overflow.number,
                Fit {
                    source: source.into(),
                    width,
                    height,
                },
            );
        }
    }
    if fits.is_empty() {
        return Ok(None);
    }
    let directory = document
        .base_dir
        .as_deref()
        .expect("prepared document has a staging directory");
    let dom = html5ever::parse_document(RcDom::default(), Default::default())
        .one(document.source.as_str());
    let mut fitted = Vec::new();
    replace_images(&dom.document, directory, &fits, None, &mut fitted)
        .map_err(|error| Error::Render(error.to_string()))?;
    if fitted.is_empty() {
        return Ok(None);
    }
    Ok(Some((with_dom(document, &dom)?, fitted)))
}

pub(super) fn verified_overflows(
    layout: &mut LayoutResult,
    candidate: &mut LayoutResult,
    before: &[Overflow],
    fitted: &[usize],
) -> Result<Option<Vec<Overflow>>, Error> {
    let remaining = overflows(candidate)?;
    let fits = remaining.iter().all(|item| {
        !fitted.contains(&item.number)
            && before.iter().any(|original| original.number == item.number)
    }) && candidate.print_pages().pages.len() == layout.print_pages().pages.len();
    Ok(fits.then_some(remaining))
}

/// Let a theme opt in to compact title spacing without overriding authored CSS.
pub(super) fn compact_title_numbers(
    document: &Document,
    layout: &LayoutResult,
    overflows: &[Overflow],
) -> Result<Vec<usize>, Error> {
    let mut numbers = Vec::new();
    if document.source.contains(COMPACT_TITLE) {
        for overflow in overflows.iter().filter(|item| item.excess_height.is_some()) {
            let titles = layout.query(
                &format!(
                    ".slide.content > [data-fixed-frame='{}'] h2",
                    overflow.number
                ),
                &QueryOptions::default(),
            )?;
            if !titles.is_empty() {
                numbers.push(overflow.number);
            }
        }
    }
    Ok(numbers)
}

pub(super) fn compact_title(document: &Document, number: usize) -> Result<Option<Document>, Error> {
    let dom = html5ever::parse_document(RcDom::default(), Default::default())
        .one(document.source.as_str());
    if mark_compact_title(&dom.document, &number.to_string()) {
        return with_dom(document, &dom).map(Some);
    }
    Ok(None)
}

fn mark_compact_title(node: &Handle, number: &str) -> bool {
    if let NodeData::Element { attrs, .. } = &node.data {
        let mut attributes = attrs.borrow_mut();
        if attributes
            .iter()
            .any(|attr| &*attr.name.local == "data-fixed-frame" && &*attr.value == number)
            && !attributes
                .iter()
                .any(|attr| &*attr.name.local == COMPACT_TITLE)
        {
            attributes.push(Attribute {
                name: QualName::new(None, ns!(), COMPACT_TITLE.into()),
                value: "".into(),
            });
            return true;
        }
    }
    node.children
        .borrow()
        .iter()
        .any(|child| mark_compact_title(child, number))
}

fn with_dom(document: &Document, dom: &RcDom) -> Result<Document, Error> {
    let mut bytes = Vec::new();
    html5ever::serialize(
        &mut bytes,
        &SerializableHandle::from(dom.document.clone()),
        Default::default(),
    )
    .map_err(|error| Error::Render(error.to_string()))?;
    let mut adjusted = document.clone();
    adjusted.source = String::from_utf8(bytes).expect("HTML serializer emits UTF-8");
    Ok(adjusted)
}

fn replace_images(
    node: &Handle,
    directory: &Path,
    fits: &BTreeMap<usize, Fit>,
    mut frame: Option<usize>,
    fitted: &mut Vec<usize>,
) -> std::io::Result<()> {
    if let NodeData::Element { name, attrs, .. } = &node.data {
        let mut attributes = attrs.borrow_mut();
        if let Some(number) = attributes
            .iter()
            .find(|attr| &*attr.name.local == "data-fixed-frame")
        {
            frame = number.value.parse().ok();
        }
        if let Some(number) = frame
            && let Some(fit) = fits.get(&number)
            && &*name.local == "img"
            && let Some(src) = attributes
                .iter_mut()
                .find(|attr| &*attr.name.local == "src" && &*attr.value == fit.source)
            && let Some(name) = resized_svg(directory, number, fit)?
        {
            src.value = name.into();
            fitted.push(number);
        }
    }
    for child in node.children.borrow().iter() {
        replace_images(child, directory, fits, frame, fitted)?;
    }
    Ok(())
}

fn resized_svg(directory: &Path, number: usize, fit: &Fit) -> std::io::Result<Option<String>> {
    let path = Path::new(&fit.source);
    // Staging emits flat local paths and rewrites all nested SVG resources.
    if path.file_name() != Some(path.as_os_str()) {
        return Ok(None);
    }
    let source = fs::read_to_string(directory.join(path))?;
    let dom = xml5ever::driver::parse_document(RcDom::default(), Default::default()).one(source);
    let children = dom.document.children.borrow();
    let Some(root) = children
        .iter()
        .find(|node| matches!(&node.data, NodeData::Element { name, .. } if &*name.local == "svg"))
    else {
        return Ok(None);
    };
    let NodeData::Element { attrs, .. } = &root.data else {
        unreachable!()
    };
    let mut attrs = attrs.borrow_mut();
    let has = |name| attrs.iter().any(|attr| &*attr.name.local == name);
    if !has("viewBox") || !has("width") || !has("height") {
        return Ok(None);
    }
    for attr in attrs.iter_mut() {
        let value = match attr.name.local.as_ref() {
            "width" => fit.width,
            "height" => fit.height,
            _ => continue,
        };
        attr.value = format!("{value}px").into();
    }
    drop(attrs);
    drop(children);
    let filename = format!("fitted-slide-{number}.svg");
    xml5ever::serialize::serialize(
        &mut fs::File::create(directory.join(&filename))?,
        &SerializableHandle::from(dom.document.clone()),
        Default::default(),
    )?;
    Ok(Some(filename))
}
