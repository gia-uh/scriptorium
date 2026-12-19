pub mod absolute;
mod anchors;
pub mod bidi;
pub mod check;
pub mod components;
pub mod construct;
pub mod counters;
pub mod dump;
pub(crate) mod fragments;
pub mod inline;
pub mod inline_size;
pub mod margin_boxes;
mod mathml;
pub mod normal_formatting;
pub mod pages;
pub mod paint_events;
mod patch_references;
pub mod query;
pub mod references;
mod relative_positioning;
pub(crate) mod stacking;
mod taffy_layout;
pub use taffy_layout::{report_pagination, take_pagination_report};
pub mod text;
pub mod writing_mode;

use crate::PixelLength;
use crate::layout::components::{
    EntityHrefs, GoToDestination, Hyperlinks, LayoutContext, NamedDestinations, Outline,
    OutlineEntry, Position, RootNode,
};
use crate::style::{
    device::Device,
    properties::computed::{GenericSize, PageSize, StyleBuilder},
};
use crate::traverse::Traverse;
use crate::tree::DomRef;
use construct::FlowConstructor;

use crate::time::Instant;
use components::{EdgeValues, TextList};
use relative_positioning::RelativePositioningSystem;
use specs::{RunNow, World, WorldExt};
use std::path::Path;

use log::info;

pub type FontMap = std::collections::HashMap<text::font::FontName, std::sync::Arc<text::Font>>;

/// Collects every layout entity that is inside an `<a href>` element and remembers its href.
///
/// Only elements and text nodes with a layout entity are recorded; the entity of the `<a>`
/// element itself is not recorded because its content is drawn by its descendants (text runs,
/// line boxes, ...).
fn collect_entity_hrefs(dom: &DomRef) -> EntityHrefs {
    use crate::parser::ElementData;
    use html5ever::{QualName, local_name, ns};

    fn walk(
        node: &DomRef,
        current_href: Option<&str>,
        map: &mut std::collections::HashMap<u32, String>,
    ) {
        // If this node is an element with an href, it becomes the new current link for its
        // descendants. Other elements pass the current link through. An `<a>` without an href
        // ends the link chain.
        let owned_href;
        let mut node_href = current_href;
        if let Some(element) = node.clone().into_element_ref() {
            let ElementData {
                name, attributes, ..
            } = &*element;
            if name.ns == ns!(html) && name.local == local_name!("a") {
                if let Some(href) =
                    attributes
                        .borrow()
                        .get(&QualName::new(None, ns!(), local_name!("href")))
                {
                    owned_href = Some(href.value.clone());
                    node_href = owned_href.as_deref();
                } else {
                    node_href = None;
                }
            }
        }

        // Record the node's layout entity, if it has one and is inside a link.
        if let (Some(href), Some(entity)) = (node_href, node.layout_entity.get()) {
            let id = entity.0.id();
            map.entry(id).or_insert_with(|| href.to_owned());
        }

        for child in crate::tree::TreeLinked::children(node) {
            walk(&child, node_href, map);
        }
    }

    let mut map = std::collections::HashMap::new();
    walk(dom, None, &mut map);
    EntityHrefs(map)
}

/// Resolves cross-reference hyperlinks once the destinations have their final page positions.
pub fn resolve_hyperlink_destinations(world: &mut World, dom: &DomRef) {
    let destinations = anchors::destinations(world, dom);
    resolve_links(world, &destinations);
}

fn resolve_links(world: &World, destinations: &NamedDestinations) {
    let mut hyperlinks = world.write_resource::<Hyperlinks>();
    for link in &mut hyperlinks.0 {
        let Some(fragment) = link.href.strip_prefix('#') else {
            continue;
        };
        link.destination = if fragment.is_empty() {
            // `href="#"` jumps to the top of the document.
            Some(GoToDestination {
                page: 0,
                x: PixelLength(0.0),
                y: PixelLength(0.0),
            })
        } else {
            destinations.0.get(fragment).cloned()
        };
    }
}

/// Collects the final positions of elements with an ID for the PDF's named destinations.
pub fn collect_named_destinations(world: &mut World, dom: &DomRef) {
    let destinations = anchors::destinations(world, dom);
    *world.write_resource::<NamedDestinations>() = destinations;
}

/// The targets of the cross-references of a document that is laid out: the counters and text
/// that the construction recorded, and the page counter on the page of each element. Must run
/// after [`collect_named_destinations`].
fn found_references(world: &World, recorded: &RecordedTargets) -> references::References {
    let destinations = world.read_resource::<NamedDestinations>();
    targets_at(world, recorded, &destinations)
}

/// The targets that the construction recorded, on the pages of `destinations`.
fn targets_at(
    world: &World,
    recorded: &RecordedTargets,
    destinations: &NamedDestinations,
) -> references::References {
    let numbers = margin_boxes::page_counter_values(world);
    let targets = recorded
        .counters
        .iter()
        .map(|(id, counters)| {
            let page = destinations
                .0
                .get(id)
                .and_then(|destination| numbers.get(destination.page).copied());
            let text = recorded.text.get(id).cloned().unwrap_or_default();
            (
                id.clone(),
                references::Target {
                    counters: counters.clone(),
                    text,
                    page,
                },
            )
        })
        .collect();
    references::References(targets)
}

/// The targets of the references of `runs` as soon as the pages are made, before the lines are:
/// `None` if a target that the document has is not placed yet (an inline element, whose place
/// is known with the lines).
fn early_targets(
    world: &World,
    dom: &DomRef,
    recorded: &RecordedTargets,
    runs: &references::ReferenceRuns,
) -> Option<references::References> {
    let destinations = anchors::destinations(world, dom);
    let placed = runs
        .runs
        .iter()
        .flat_map(|run| &run.spans)
        .filter_map(|span| span.id.as_deref())
        .all(|id| !recorded.counters.contains_key(id) || destinations.0.contains_key(id));
    placed.then(|| targets_at(world, recorded, &destinations))
}

/// Collects the elements with a `bookmark-level` (by default `h1` to `h6`) for the outline of the
/// PDF.
///
/// An element that is not laid out (`display: none`) or has no label is left out, as are the
/// contents of SVG images. Must run after pagination, like [`resolve_hyperlink_destinations`].
pub fn collect_outline(world: &mut World, dom: &DomRef) {
    use crate::style::properties::computed::ComputedValues;
    use crate::style::properties::specified::BookmarkLevel;
    use html5ever::{local_name, ns};

    fn walk(
        node: &DomRef,
        positions: &specs::ReadStorage<Position>,
        styles: &specs::ReadStorage<ComputedValues>,
        out: &mut Vec<OutlineEntry>,
    ) {
        if let Some(element) = node.clone().into_element_ref() {
            if element.name.ns != ns!(html) && element.name.local == local_name!("svg") {
                return;
            }
            let layout = node.layout_entity.get().map(|entity| entity.0);
            if let Some(entity) = layout {
                if let (Some(style), Some(&Position { x, y, page, .. })) =
                    (styles.get(entity), positions.get(entity))
                {
                    if let BookmarkLevel::Level(level) = style.page.bookmark_level {
                        let mut text = String::new();
                        crate::tagging::text_content(node, &mut text);
                        let text = crate::tagging::collapse_whitespace(&text);
                        let title = style
                            .page
                            .bookmark_label
                            .resolve(&text, |name| crate::tagging::attribute(&element, name));
                        let title = crate::tagging::collapse_whitespace(&title);
                        if !title.is_empty() {
                            out.push(OutlineEntry {
                                level,
                                closed: style.page.bookmark_state
                                    == crate::style::properties::specified::BookmarkState::Closed,
                                title,
                                destination: GoToDestination { page, x, y },
                            });
                        }
                    }
                }
            }
        }
        for child in crate::tree::TreeLinked::children(node) {
            walk(&child, positions, styles, out);
        }
    }

    let mut entries = Vec::new();
    {
        let positions = world.read_storage::<Position>();
        let styles = world.read_storage::<ComputedValues>();
        walk(dom, &positions, &styles, &mut entries);
    }
    world.write_resource::<Outline>().0 = entries;
}

/// The style of the page: what the `@page` rules without a selector set.
fn page_style(
    styles: &crate::style::parse::Styles,
    root_custom: &std::sync::Arc<crate::style::properties::custom::CustomProperties>,
) -> crate::style::properties::computed::ComputedValues {
    let rules: Vec<_> = styles
        .rules_iter()
        .filter(|rule| rule.page_selector() == Some(&crate::style::parse::PageSelector::any()))
        .collect();
    let custom = pages::custom_properties(&rules, root_custom);
    let mut style_builder = StyleBuilder::new(pages::parent_style(&custom));
    style_builder.apply_cascade(pages::declarations(&rules).iter().copied());
    style_builder.build()
}

/// The size of a page: `size` replaces the default size, which is the size of the device (A4 unless
/// the caller asks for another page size). `width` and `height` do not apply to the page context
/// (CSS Page 3: only to the margin boxes).
fn page_box(
    style: &crate::style::properties::computed::ComputedValues,
    device: Device,
) -> (PixelLength, PixelLength) {
    let (mut width, mut height) = (device.width, device.height);
    match style.page.size {
        PageSize::Auto => {}
        PageSize::Dimensions {
            width: w,
            height: h,
        } => (width, height) = (w, h),
        PageSize::Orientation { landscape } => {
            if (width < height) == landscape {
                (width, height) = (height, width);
            }
        }
    }
    (width, height)
}

/// The height of the page of a document that is cropped, in pixels: it is not meant to limit
/// anything (the page is cropped to the content), but is finite to keep the precision of the
/// coordinates, which are counted from the top of the page.
const CROP_PAGE_HEIGHT: f32 = 100_000.0;

pub fn layout(
    dom: DomRef,
    device: Device,
    crop: bool,
    stylesheet_base_dir: &Path,
) -> Result<LayoutContext, String> {
    layout_with_references(
        dom,
        device,
        crop,
        stylesheet_base_dir,
        None,
        Default::default(),
        Passes::default(),
    )
}

/// What a layout of [`layout_resolved`] does with the references (`target-counter()` and the
/// like): whether it puts placeholders in their places, because nothing is known of the targets
/// yet, and whether it patches their texts once it knows the targets.
#[derive(Debug, Default, Clone, Copy)]
pub struct Passes {
    pub provisional: bool,
    pub patch: bool,
}

/// A style sheet that applies to every document in addition to its own: it comes after the user
/// agent style sheet and before the style sheets of the document, so that the document wins ties.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedStylesheet {
    pub css: std::sync::Arc<str>,
    /// What the relative URLs of the style sheet (`@font-face` sources) are relative to.
    pub base_dir: std::path::PathBuf,
}

/// What a layout found out about the targets of cross-references, in the layout context.
#[derive(Debug, Default)]
pub struct FoundReferences {
    /// Whether the document reads targets (`target-counter()` and the like) at all.
    pub used: bool,
    pub references: references::References,
    /// The targets that the texts of the references were patched for, if they were (see
    /// [`patch_references`]): the layout is for them, and not for what it was given.
    pub patched_for: Option<references::References>,
    /// Whether the layout stopped after a patch that changed the lines of a paragraph: it is of
    /// no use, and `references` are the targets to lay the document out for again.
    pub discarded: bool,
}

/// The most layouts of one document that its cross-references are given.
const MAX_REFERENCE_PASSES: usize = 5;

/// Lays a document out, and again if its `target-counter()` and the like read page numbers that
/// the previous layout got wrong: the numbers (and so the text, and maybe the pages) of one
/// layout are the input of the next, until they do not change. `parse` makes the DOM, which a
/// layout changes (it adds the generated content), so every layout gets a new one.
///
/// The numbers need not settle (a reference can move its own target to another page and back):
/// after [`MAX_REFERENCE_PASSES`] layouts the last one is the result.
pub fn layout_resolved(
    parse: &dyn Fn() -> Result<DomRef, String>,
    device: Device,
    crop: bool,
    stylesheet_base_dir: &Path,
    shared: Option<&SharedStylesheet>,
) -> Result<(DomRef, LayoutContext), String> {
    let mut known = std::rc::Rc::new(references::References::default());
    for pass in 1.. {
        let dom = parse()?;
        // (the first layout puts placeholders where the targets are read, and every layout but
        // the last may patch them, see `patch_references`)
        let passes = Passes {
            provisional: pass == 1,
            patch: pass < MAX_REFERENCE_PASSES,
        };
        let context = layout_with_references(
            dom.clone(),
            device,
            crop,
            stylesheet_base_dir,
            shared,
            known.clone(),
            passes,
        )?;
        let found = std::mem::take(&mut *context.write_resource::<FoundReferences>());
        let laid_out_for = found.patched_for.as_ref().unwrap_or(&*known);
        if !found.discarded && (!found.used || found.references == *laid_out_for) {
            return Ok((dom, context));
        }
        if pass >= MAX_REFERENCE_PASSES {
            log::warn!(
                "The page numbers of the cross-references did not settle after {pass} layouts"
            );
            return Ok((dom, context));
        }
        known = std::rc::Rc::new(found.references);
    }
    unreachable!()
}

/// What the layout of the content knows about the elements with an `id`, from the construction.
struct RecordedTargets {
    used: bool,
    counters: std::collections::HashMap<String, std::collections::HashMap<String, Vec<i64>>>,
    text: std::collections::HashMap<String, String>,
}

/// The text content of the elements with an `id`: generated content and elements that are not
/// displayed do not count, and white space is collapsed.
fn collect_target_text(dom: &DomRef) -> std::collections::HashMap<String, String> {
    use crate::parser::ParsedData;
    use html5ever::{QualName, local_name, ns};

    fn text_of(node: &DomRef, out: &mut String) {
        for child in crate::tree::TreeLinked::children(node) {
            match &child.html_data {
                ParsedData::Text(text) => out.push_str(&text.borrow()),
                ParsedData::Element(data) => {
                    if data.pseudo_element().is_some() {
                        continue;
                    }
                    if crate::tree::NodeData::style(&child).is_some_and(|style| {
                        style.box_.display == crate::style::properties::computed::Display::None
                    }) {
                        continue;
                    }
                    text_of(&child, out);
                }
                _ => {}
            }
        }
    }
    fn walk(node: &DomRef, out: &mut std::collections::HashMap<String, String>) {
        if let ParsedData::Element(data) = &node.html_data {
            let id = data
                .attributes
                .borrow()
                .get(&QualName::new(None, ns!(), local_name!("id")))
                .map(|a| a.value.to_string());
            if let Some(id) = id.filter(|id| !id.is_empty()) {
                if !out.contains_key(&id) {
                    let mut text = String::new();
                    text_of(node, &mut text);
                    out.insert(id, text.split_whitespace().collect::<Vec<_>>().join(" "));
                }
            }
        }
        for child in crate::tree::TreeLinked::children(node) {
            walk(&child, out);
        }
    }
    let mut out = std::collections::HashMap::new();
    walk(dom, &mut out);
    out
}

pub fn layout_with_references(
    dom: DomRef,
    device: Device,
    crop: bool,
    stylesheet_base_dir: &Path,
    shared: Option<&SharedStylesheet>,
    known: std::rc::Rc<references::References>,
    passes: Passes,
) -> Result<LayoutContext, String> {
    // here we set the layout passes
    let world = World::new();

    let mut time_before = Instant::now();
    let mut flow_constructor = FlowConstructor::new(world, stylesheet_base_dir.to_path_buf());
    // The media queries are evaluated for the page, whose size the style sheets may set (even
    // in a `@media` block): read them again for the size they ended up with, until it is stable.
    let mut media = crate::style::media::MediaEnv::from(device);
    for _ in 0..3 {
        flow_constructor.styles.set_media(media);
        if let Some(shared) = shared {
            flow_constructor.read_shared_stylesheet(shared);
        }
        dom.traverse(&mut construct::StylesheetReader(&mut flow_constructor));
        if crop {
            break;
        }
        let (width, height) = page_box(
            &page_style(&flow_constructor.styles, &Default::default()),
            device,
        );
        let found = crate::style::media::MediaEnv {
            width: width.to_px(),
            height: height.to_px(),
        };
        if (found.width - media.width).abs() < 0.01 && (found.height - media.height).abs() < 0.01 {
            break;
        }
        media = found;
        flow_constructor.styles.clear_author_rules();
    }
    flow_constructor.use_document_fonts();
    // `vw` and `vh` are relative to the page area
    if !crop {
        // (the root element has no style yet: only the custom properties of the `@page` rules are known)
        let style = page_style(&flow_constructor.styles, &Default::default());
        let (width, height) = page_box(&style, device);
        let margin = |value: GenericSize, container: PixelLength| {
            value
                .absolute(Default::default(), container)
                .max(PixelLength::ZERO)
        };
        crate::style::properties::computed::set_viewport(
            (width
                - margin(style.margin.margin_left, width)
                - margin(style.margin.margin_right, width))
            .to_px(),
            (height
                - margin(style.margin.margin_top, width)
                - margin(style.margin.margin_bottom, width))
            .to_px(),
        );
    }
    flow_constructor.set_known_references(known.clone(), passes.provisional);
    dom.traverse(&mut flow_constructor);
    flow_constructor.ensure_root();
    info!("TIMED: construct {:?}", time_before.elapsed());
    let reference_runs = flow_constructor.take_reference_runs();
    let recorded = RecordedTargets {
        used: flow_constructor.uses_references,
        counters: std::mem::take(&mut flow_constructor.recorded_counters),
        text: if flow_constructor.uses_references {
            collect_target_text(&dom)
        } else {
            Default::default()
        },
    };

    // dom.serialize_dot_graph(&mut std::fs::File::create("graph.dot").unwrap())
    //     .unwrap();

    // get page style
    let root_custom = flow_constructor.root_custom_properties();
    let style = page_style(&flow_constructor.styles, &root_custom);

    // Page margins cannot be negative: a negative margin would move the content, and with it
    // the text, off the page where it is silently lost. Clamp instead of rendering a blank
    // document.
    let page_margin = |value: GenericSize, container_size: PixelLength| {
        value
            .absolute(Default::default(), container_size)
            .max(PixelLength(0.0))
    };
    let margin;
    let mut page_width;
    let page_height;
    if crop {
        // One page without margins (no `@page`, no margin boxes), as wide as the content needs
        // (measured by the layout) and as high as `CROP_PAGE_HEIGHT`: the media box is then
        // fitted to what is painted. A document that is taller than that has several pages.
        margin = Default::default();
        page_width = PixelLength(0.0);
        page_height = PixelLength(CROP_PAGE_HEIGHT);
    } else {
        let (width, height) = page_box(&style, device);
        page_width = width;
        page_height = height;
        margin = EdgeValues {
            top: page_margin(style.margin.margin_top, width),
            left: page_margin(style.margin.margin_left, width),
            bottom: page_margin(style.margin.margin_bottom, width),
            right: page_margin(style.margin.margin_right, width),
        };
    }

    // The left and right margins of the kinds of pages (the inner and outer margins of a book)
    let rtl = flow_constructor.is_rtl();
    let mut page_styles = pages::PageStyles::default();
    let mut page_margins = pages::PageMargins {
        rtl,
        base: margin,
        ..Default::default()
    };
    if !crop {
        page_margins.keys = pages::selected_names(&flow_constructor.styles);
        page_styles.keys = page_margins.keys.clone();
        // the style of every kind of page, for what is done after the pages are chosen (the
        // background)
        for page in pages::representative_pages(&page_styles.keys, rtl, pages::Scope::Full) {
            let rules = pages::matching_rules(&flow_constructor.styles, &page);
            let custom = pages::custom_properties(&rules, &root_custom);
            let mut style_builder = StyleBuilder::new(pages::parent_style(&custom));
            style_builder.apply_cascade(pages::declarations(&rules).iter().copied());
            page_styles
                .pages
                .insert(page, std::sync::Arc::new(style_builder.build()));
        }
        // the size and the margins of the kinds of pages that the kernel can tell apart
        for page in pages::representative_pages(&page_margins.keys, rtl, pages::Scope::Geometry) {
            let rules =
                pages::matching_rules_in(&flow_constructor.styles, &page, pages::Scope::Geometry);
            let custom = pages::custom_properties(&rules, &root_custom);
            let mut style_builder = StyleBuilder::new(pages::parent_style(&custom));
            style_builder.apply_cascade(pages::declarations(&rules).iter().copied());
            let style = style_builder.build();
            let areas = || rules.iter().flat_map(|rule| &rule.footnote_area);
            if areas().next().is_some() {
                let normal = areas().flat_map(|area| area.normal_declarations());
                let important = areas().flat_map(|area| area.important_declarations());
                let declarations: Vec<_> = normal.chain(important).collect();
                let mut builder = StyleBuilder::new(style.clone());
                builder.apply_cascade(declarations.into_iter());
                page_margins
                    .footnote_areas
                    .insert(page.clone(), std::sync::Arc::new(builder.build()));
            }
            // the size of the page: `size` of a rule for a kind of page replaces the plain size
            let (width, height) = page_box(&style, device);
            let (plain_width, plain_height) =
                page_box(&page_style(&flow_constructor.styles, &root_custom), device);
            if width != plain_width || height != plain_height {
                page_margins.sizes.insert(page.clone(), (width, height));
            }
            page_margins.pages.insert(
                page,
                EdgeValues {
                    top: page_margin(style.margin.margin_top, width),
                    left: page_margin(style.margin.margin_left, width),
                    bottom: page_margin(style.margin.margin_bottom, width),
                    right: page_margin(style.margin.margin_right, width),
                },
            );
        }
    }

    let margin_boxes = if crop {
        Default::default()
    } else {
        flow_constructor.resolve_margin_boxes()
    };

    // the style sheets and the `foreignObject` elements of the SVG images, for their content
    let (shared_styles, islands) = flow_constructor.take_shared();
    let mut layout_context = flow_constructor.layout_context();
    layout_context.insert(margin_boxes);
    layout_context.insert(page_margins);
    layout_context.insert(page_styles);

    // Record which layout entities are part of a hyperlink so that the clickable areas can be
    // computed when the line boxes are created.
    let entity_hrefs = collect_entity_hrefs(&dom);
    layout_context.insert(entity_hrefs);
    anchors::track_inline_anchors(&layout_context, &dom);
    // The logical structure (tagged PDF) follows the DOM; the content that is painted below is
    // tagged with the nodes of this tree.
    let structure = crate::tagging::StructureTree::build_with_footnotes(&dom, &layout_context);
    layout_context.insert(structure);
    layout_context.insert(Hyperlinks::default());
    layout_context.insert(Outline::default());
    layout_context.insert(NamedDestinations::default());
    layout_context.insert(FoundReferences::default());

    layout_context.register::<components::IntrinsicSize>();
    layout_context.register::<components::ContainingBlock>();

    let mut math_renderer = mathml::MathFormat {};
    math_renderer.setup(&mut layout_context);

    time_before = Instant::now();
    math_renderer.run_now(&layout_context);
    info!("TIMED: math {:?}", time_before.elapsed());

    // (`FindPossibleLineBreaks` sizes them for the text of the world)
    layout_context.insert(text::GlyphStore::default());
    layout_context.insert(inline::BreakPointStore::default());
    let mut break_points_finder = inline::FindPossibleLineBreaks::default();
    time_before = Instant::now();
    break_points_finder.run_now(&layout_context);
    info!("TIMED: line breaks {:?}", time_before.elapsed());

    // perform the layout routines
    layout_context.insert(TextList::default());
    layout_context.insert(components::AbsoluteGroups::default());
    layout_context.insert(components::PageGeometry {
        width: page_width,
        height: page_height,
        margin,
    });
    let RootNode(root_entity) = *layout_context.read_resource();
    let root_entity = root_entity.expect("Could not find root entity.");
    time_before = Instant::now();
    page_width = taffy_layout::TaffyBlockLayout {
        root_entity,
        page_width,
        page_height,
        margin,
        shrink_wrap: crop,
    }
    .run_sized(&mut layout_context)?;
    // (the width of a cropped document is known only now)
    layout_context.insert(components::PageGeometry {
        width: page_width,
        height: page_height,
        margin,
    });
    info!("TIMED: block layout {:?}", time_before.elapsed());

    // The targets of the references are known now that the pages are: if they are not what the
    // construction knew, the texts of the references are patched for them (`patch_references`).
    let mut patched_for = None;
    if recorded.used && passes.patch {
        if let Some(targets) = early_targets(&layout_context, &dom, &recorded, &reference_runs)
            .filter(|targets| *targets != *known)
        {
            time_before = Instant::now();
            let patched = patch_references::patch(&mut layout_context, &reference_runs, &targets);
            info!(
                "TIMED: patch references {:?} ({:?})",
                time_before.elapsed(),
                patched
            );
            match patched {
                patch_references::Patched::Done => {
                    // (the text of a link, which the structure takes from the DOM, has the new text)
                    let structure =
                        crate::tagging::StructureTree::build_with_footnotes(&dom, &layout_context);
                    layout_context.insert(structure);
                    patched_for = Some(targets);
                }
                patch_references::Patched::Unpatchable => {}
                patch_references::Patched::Broken => {
                    *layout_context.write_resource::<FoundReferences>() = FoundReferences {
                        used: true,
                        references: targets,
                        patched_for: None,
                        discarded: true,
                    };
                    return Ok(layout_context);
                }
            }
        }
    }

    let mut place_inline_blocks = inline::PlaceInlineBlocks;
    place_inline_blocks.setup(&mut layout_context);
    place_inline_blocks.run_now(&layout_context);
    writing_mode::PlaceAnchoredGroups.run_now(&layout_context);

    let mut line_box_creator = inline::LineBoxCreator;
    line_box_creator.setup(&mut layout_context);
    time_before = Instant::now();
    line_box_creator.run_now(&layout_context);
    info!("TIMED: line boxes {:?}", time_before.elapsed());

    let mut list_marker_creator = inline::ListMarkerCreator;
    list_marker_creator.setup(&mut layout_context);
    time_before = Instant::now();
    list_marker_creator.run_now(&layout_context);
    info!("TIMED: list markers {:?}", time_before.elapsed());

    let mut relative_positioning_system = RelativePositioningSystem;
    relative_positioning_system.run_now(&mut layout_context);

    // at this point the positions of all elements are fixed and should not be changed anymore

    let mut math_layout = mathml::LayoutMathGlyphs {};
    math_layout.setup(&mut layout_context);
    time_before = Instant::now();
    math_layout.run_now(&layout_context);
    info!("TIMED: math paint {:?}", time_before.elapsed());

    // headers and footers need the final number of pages, and the strings of the pages
    let strings = margin_boxes::collect_page_strings(&layout_context, &dom);
    layout_context.insert(strings);
    let mut margin_box_paint = margin_boxes::MarginBoxPaint;
    margin_box_paint.setup(&mut layout_context);
    margin_box_paint.run_now(&layout_context);

    let mut pages_create = normal_formatting::PagesCreate {
        page_width,
        page_height,
    };
    pages_create.setup(&mut layout_context);
    pages_create.run_now(&layout_context);
    fragments::finalize(&layout_context);

    // Resolve cross-reference links (`href="#..."`) to their destinations now that all positions
    // are final. Only possible here because the page of every element is only known after
    // pagination.
    let destinations = anchors::destinations(&layout_context, &dom);
    resolve_links(&layout_context, &destinations);
    layout_context.insert(destinations);
    collect_outline(&mut layout_context, &dom);
    if recorded.used {
        let references = found_references(&layout_context, &recorded);
        *layout_context.write_resource::<FoundReferences>() = FoundReferences {
            used: true,
            references,
            patched_for,
            discarded: false,
        };
    }
    let labels = margin_boxes::page_label_ranges(&layout_context);
    layout_context.insert(margin_boxes::PageLabels(labels));

    layout_islands(
        &mut layout_context,
        shared_styles,
        islands,
        stylesheet_base_dir,
    )?;

    Ok(layout_context)
}

/// Lays out the content of the `foreignObject` elements of the SVG images, each as a page of the
/// size of the element, and stores the pages in `main` (`display_list::IslandPages`).
///
/// The content of an element can contain SVG images with `foreignObject` elements of their own.
/// They are added to the list and come after the element that has them.
fn layout_islands(
    main: &mut World,
    mut styles: crate::style::parse::Styles,
    mut islands: Vec<construct::IslandSpec>,
    base_dir: &Path,
) -> Result<(), String> {
    let mut pages = vec![];
    let mut index = 0;
    while index < islands.len() {
        let spec = islands[index].clone();
        index += 1;
        let size = (PixelLength(spec.width), PixelLength(spec.height));
        if spec.width <= 0.0 || spec.height <= 0.0 {
            pages.push(Default::default());
            continue;
        }
        let fonts: FontMap = (*main.read_resource::<FontMap>()).clone();
        let mut constructor = FlowConstructor::for_island(
            World::new(),
            base_dir.to_path_buf(),
            std::mem::replace(&mut styles, crate::style::parse::Styles::empty()),
            fonts,
            (spec.node.clone(), spec.width, spec.height),
            std::mem::take(&mut islands),
        );
        constructor.construct_island();
        let (back_styles, back_islands) = constructor.take_shared();
        styles = back_styles;
        islands = back_islands;
        let mut world = constructor.layout_context();
        run_island_passes(&mut world, size.0, size.1)?;
        let mut printed = crate::display_list::generate_unprepared_display_list(&mut world);
        // the fonts that the content uses are embedded with the rest
        {
            let island_fonts = world.read_resource::<FontMap>();
            let mut main_fonts = main.write_resource::<FontMap>();
            for (name, font) in island_fonts.iter() {
                main_fonts
                    .entry(name.clone())
                    .or_insert_with(|| font.clone());
            }
        }
        // the first page is the visible one; what does not fit is cut off, like the content of
        // a `foreignObject`
        let mut page = if printed.pages.is_empty() {
            Default::default()
        } else {
            printed.pages.swap_remove(0)
        };
        page.width = size.0;
        page.height = size.1;
        pages.push(page);
    }
    main.insert(crate::display_list::IslandPages(pages));
    Ok(())
}

/// The layout of a document that is one block of a given size, like a page: no margins, no
/// headers or footers, no links and no structure.
fn run_island_passes(
    world: &mut World,
    width: PixelLength,
    height: PixelLength,
) -> Result<(), String> {
    world.insert(margin_boxes::MarginBoxes::default());
    world.insert(pages::PageMargins::default());
    world.insert(pages::PageStyles::default());
    world.insert(EntityHrefs::default());
    world.insert(crate::tagging::StructureTree::default());
    world.insert(Hyperlinks::default());
    world.register::<components::IntrinsicSize>();
    world.register::<components::ContainingBlock>();

    let mut math_renderer = mathml::MathFormat {};
    math_renderer.setup(world);
    math_renderer.run_now(world);

    // (`FindPossibleLineBreaks` sizes them for the text of the world)
    world.insert(text::GlyphStore::default());
    world.insert(inline::BreakPointStore::default());
    let mut break_points_finder = inline::FindPossibleLineBreaks::default();
    break_points_finder.run_now(world);

    world.insert(TextList::default());
    world.insert(components::AbsoluteGroups::default());
    let margin = EdgeValues::default();
    world.insert(components::PageGeometry {
        width,
        height,
        margin,
    });
    let RootNode(root_entity) = *world.read_resource();
    let root_entity = root_entity.ok_or("the content of a foreignObject has no root")?;
    taffy_layout::TaffyBlockLayout {
        root_entity,
        page_width: width,
        page_height: height,
        margin,
        shrink_wrap: false,
    }
    .run(world)?;

    let mut place_inline_blocks = inline::PlaceInlineBlocks;
    place_inline_blocks.setup(world);
    place_inline_blocks.run_now(world);
    writing_mode::PlaceAnchoredGroups.run_now(world);

    let mut line_box_creator = inline::LineBoxCreator;
    line_box_creator.setup(world);
    line_box_creator.run_now(world);

    let mut list_marker_creator = inline::ListMarkerCreator;
    list_marker_creator.setup(world);
    list_marker_creator.run_now(world);

    RelativePositioningSystem.run_now(world);

    let mut math_layout = mathml::LayoutMathGlyphs {};
    math_layout.setup(world);
    math_layout.run_now(world);

    let mut pages_create = normal_formatting::PagesCreate {
        page_width: width,
        page_height: height,
    };
    pages_create.setup(world);
    pages_create.run_now(world);
    fragments::finalize(world);
    Ok(())
}
