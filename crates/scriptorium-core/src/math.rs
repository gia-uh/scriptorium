use crate::Result;
use regex::Regex;
use roxmltree::Node;
use std::sync::LazyLock;

static PAINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^scale\(([-.0-9]+),([-.0-9]+)\) translate\(0, ([-.0-9]+)\)$").unwrap()
});
static NESTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^translate\(0 ([-.0-9]+)\) matrix\(1 0 0 -1 0 0\) scale\(([-.0-9]+)\)$").unwrap()
});
static IDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(\b(?:id|href)="\#?)(MJX-[^"]+)"#).unwrap());

fn viewport(node: Node<'_, '_>) -> Result<[f64; 4]> {
    let values = node
        .attribute("viewBox")
        .ok_or("missing SVG viewBox")?
        .split_whitespace()
        .map(str::parse::<f64>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    values.try_into().map_err(|_| "invalid SVG viewBox".into())
}

/// MathJax represents a tagged display as two full-width nested SVG viewports:
/// one centers the equation and the other right-aligns the tag. Replace the
/// two one-unit alignment viewBoxes with ordinary transforms in one viewBox.
pub(crate) fn tagged(svg: &str) -> Result<String> {
    if !svg.contains("data-labels=\"true\"") {
        return Ok(svg.into());
    }
    let xml = roxmltree::Document::parse(svg)?;
    let root = xml.root_element();
    let views: Vec<_> = root
        .descendants()
        .filter(|n| n.has_tag_name("svg") && *n != root)
        .collect();
    let [body, label] = views.as_slice() else {
        return Err("unrecognized tagged SVG viewports".into());
    };
    let parent = body
        .parent_element()
        .ok_or("missing tagged SVG viewport parent")?;
    let paint = root
        .children()
        .find(|n| n.has_tag_name("g"))
        .ok_or("missing tagged SVG paint group")?;
    let body_group = body.first_element_child().ok_or("missing equation group")?;
    let label_group = label
        .first_element_child()
        .ok_or("missing equation label")?;
    let [center, top, stub, height] = viewport(*body)?;
    let [right, label_top, label_stub, label_height] = viewport(*label)?;
    let paint_transform = PAINT
        .captures(paint.attribute("transform").unwrap_or(""))
        .ok_or("unrecognized SVG paint transform")?;
    let scale: f64 = paint_transform[1].parse()?;
    let nested = NESTED
        .captures(parent.attribute("transform").unwrap_or(""))
        .ok_or("unrecognized SVG alignment transform")?;
    if body.attribute("data-table") != Some("true")
        || label.attribute("data-labels") != Some("true")
        || label.parent_element() != Some(parent)
        || body.attribute("preserveAspectRatio") != Some("xMidYMid")
        || label.attribute("preserveAspectRatio") != Some("xMaxYMid")
        || (top, stub, height) != (label_top, label_stub, label_height)
        || stub != 1.0
        || height <= 0.0
        || scale <= 0.0
        || top != paint_transform[3].parse::<f64>()?
        || scale != -paint_transform[2].parse::<f64>()?
        || top != -nested[1].parse::<f64>()?
        || (scale * nested[2].parse::<f64>()? - 1.0).abs() >= 0.001
        || [body_group, label_group].iter().any(|g| {
            g.attribute("transform") != Some("matrix(1 0 0 -1 0 0)")
                || g.next_sibling_element().is_some()
        })
        || root.attribute("viewBox").is_some()
    {
        return Err("unrecognized tagged SVG alignment geometry".into());
    }
    let reserve = right + height;
    let width = 2.0 * (center + reserve);
    let insert = root.range().start + "<svg".len();
    let transform = parent
        .attributes()
        .find(|a| a.name() == "transform")
        .unwrap();
    let group = |node: Node<'_, '_>, x| {
        svg[node.range()].replacen(
            "transform=\"matrix(1 0 0 -1 0 0)\"",
            &format!("transform=\"translate({x} 0)\""),
            1,
        )
    };
    let mut output = svg.to_owned();
    output.replace_range(label.range(), &group(label_group, width - right));
    output.replace_range(body.range(), &group(body_group, reserve));
    output.replace_range(transform.range(), "");
    output.insert_str(
        insert,
        &format!(" viewBox=\"0 0 {} {}\"", width * scale, height * scale),
    );
    Ok(output)
}

pub(crate) fn scope_ids(svg: &str, occurrence: usize) -> String {
    IDS.replace_all(svg, |c: &regex::Captures| {
        format!("{}formula-{occurrence}-{}", &c[1], &c[2])
    })
    .into_owned()
}
