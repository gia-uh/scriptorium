use cssparser::{Delimiter, Parser, Token};
use html5ever::{ns, tendril::TendrilSink};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Frame {
    pub html: String,
    pub blocks: Vec<String>,
    pub anchors: BTreeSet<String>,
    pub links: BTreeMap<String, String>,
    pub origins: Vec<BlockOrigin>,
}

pub(super) struct BlockOrigin {
    pub block: usize,
    pub kind: String,
    pub id: Option<String>,
}

impl Frame {
    pub fn assign_blocks(&mut self, ids: Vec<String>) {
        const PREFIX: &str = " data-preview-block=\"b";
        let mut html = String::new();
        let mut position = 0;
        for (start, _) in self.html.match_indices(PREFIX) {
            let value = start + PREFIX.len();
            let end = value
                + self.html[value..]
                    .find('"')
                    .expect("generated block ID is closed");
            let index: usize = self.html[value..end]
                .parse()
                .expect("generated block ordinal");
            html.push_str(&self.html[position..value - 1]);
            html.push_str(&ids[index]);
            position = end;
        }
        html.push_str(&self.html[position..]);
        self.html = html;
        self.blocks = ids;
    }
}

pub(super) fn clean(
    html: &str,
    marker: Option<&str>,
    mut asset: impl FnMut(&str) -> Option<String>,
    mut stylesheet: impl FnMut(&str) -> Option<String>,
) -> Frame {
    let dom = html5ever::parse_document(RcDom::default(), Default::default()).one(html);
    let mut frame = Frame {
        html: String::new(),
        blocks: Vec::new(),
        anchors: BTreeSet::new(),
        links: BTreeMap::new(),
        origins: Vec::new(),
    };
    node(
        &dom.document,
        &mut frame,
        &mut asset,
        &mut stylesheet,
        marker,
        None,
        false,
    );
    frame
}

fn escaped(value: &str, buf: &mut String) {
    for ch in value.chars() {
        match ch {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            '"' => buf.push_str("&quot;"),
            _ => buf.push(ch),
        }
    }
}

fn attribute(buf: &mut String, key: &str, value: &str) {
    buf.push(' ');
    buf.push_str(key);
    buf.push_str("=\"");
    escaped(value, buf);
    buf.push('"');
}

fn node(
    node: &Handle,
    frame: &mut Frame,
    asset: &mut impl FnMut(&str) -> Option<String>,
    stylesheet: &mut impl FnMut(&str) -> Option<String>,
    marker: Option<&str>,
    inherited: Option<usize>,
    in_position_block: bool,
) {
    match &node.data {
        NodeData::Document => children(
            node,
            frame,
            asset,
            stylesheet,
            marker,
            inherited,
            in_position_block,
        ),
        NodeData::Text { contents } => escaped(&contents.borrow(), &mut frame.html),
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.as_ref();
            let svg = name.ns == ns!(svg);
            if name.ns != ns!(html) && (!svg || !safe_svg(tag)) {
                return;
            }
            if !svg
                && matches!(
                    tag,
                    "script"
                        | "noscript"
                        | "iframe"
                        | "object"
                        | "embed"
                        | "template"
                        | "base"
                        | "meta"
                        | "title"
                        | "input"
                        | "button"
                        | "select"
                        | "textarea"
                )
            {
                return;
            }
            let attrs = attrs.borrow();
            let origin = marker
                .and_then(|marker| {
                    let value = attrs
                        .iter()
                        .find(|attr| &*attr.name.local == "data-preview-source")?;
                    value
                        .value
                        .strip_prefix(marker)?
                        .strip_prefix('-')?
                        .parse()
                        .ok()
                })
                .or(inherited);
            if tag == "style" {
                let mut css = String::new();
                for child in node.children.borrow().iter() {
                    if let NodeData::Text { contents } = &child.data {
                        css.push_str(&contents.borrow());
                    }
                }
                add_style(&clean_css(&css, asset, stylesheet), &mut frame.html);
                return;
            }
            if tag == "link" {
                // Authored link elements are inert. Selected stylesheet bytes
                // enter via the same capture callback as CSS imports.
                if attrs.iter().any(|attr| {
                    &*attr.name.local == "rel" && attr.value.eq_ignore_ascii_case("stylesheet")
                }) && let Some(href) = attrs.iter().find(|attr| &*attr.name.local == "href")
                    && let Some(css) = stylesheet(&href.value)
                {
                    add_style(&css, &mut frame.html);
                }
                return;
            }
            if !svg && !safe_html(tag) {
                children(
                    node,
                    frame,
                    asset,
                    stylesheet,
                    marker,
                    origin,
                    in_position_block,
                );
                return;
            }
            frame.html.push('<');
            frame.html.push_str(tag);
            let position_block = block_element(tag) && !(svg && in_position_block);
            if position_block && let Some(block) = origin {
                let id = format!("b{}", frame.blocks.len());
                attribute(&mut frame.html, "data-preview-block", &id);
                frame.blocks.push(id);
                frame.origins.push(BlockOrigin {
                    block,
                    kind: tag.to_owned(),
                    id: attrs
                        .iter()
                        .find(|attr| &*attr.name.local == "id")
                        .map(|attr| attr.value.to_string()),
                });
            }
            for attr in attrs.iter() {
                let key = attr.name.local.as_ref();
                let value = attr.value.as_ref();
                if key == "id" {
                    frame.anchors.insert(value.to_owned());
                    attribute(&mut frame.html, key, value);
                } else if key == "style"
                    || svg && matches!(key, "fill" | "stroke" | "filter" | "mask" | "clip-path")
                {
                    let css = clean_css(value, asset, &mut |_| None);
                    attribute(&mut frame.html, key, &css);
                } else if tag == "a" && key == "href" {
                    if local_link(value) {
                        let id = format!("l{}", frame.links.len());
                        frame.links.insert(id.clone(), value.into());
                        attribute(&mut frame.html, "data-preview-link", &id);
                        attribute(&mut frame.html, "tabindex", "0");
                        attribute(&mut frame.html, "role", "link");
                    } else {
                        attribute(&mut frame.html, "title", value);
                    }
                } else if matches!(
                    (tag, key),
                    ("img" | "audio" | "video" | "source", "src")
                        | ("video", "poster")
                        | ("image" | "use", "href")
                ) {
                    if svg && value.starts_with('#') {
                        attribute(&mut frame.html, key, value);
                    } else if let Some(data) = asset(value).filter(|data| data.starts_with("data:"))
                    {
                        attribute(&mut frame.html, key, &data);
                    }
                } else if safe_attribute(key, svg) {
                    attribute(&mut frame.html, key, value);
                }
            }
            frame.html.push('>');
            children(
                node,
                frame,
                asset,
                stylesheet,
                marker,
                origin,
                in_position_block || position_block,
            );
            if svg || !matches!(tag, "area" | "br" | "col" | "hr" | "img" | "source" | "wbr") {
                frame.html.push_str("</");
                frame.html.push_str(tag);
                frame.html.push('>');
            }
        }
        _ => {}
    }
}

fn children(
    parent: &Handle,
    frame: &mut Frame,
    asset: &mut impl FnMut(&str) -> Option<String>,
    stylesheet: &mut impl FnMut(&str) -> Option<String>,
    marker: Option<&str>,
    origin: Option<usize>,
    in_position_block: bool,
) {
    for child in parent.children.borrow().iter() {
        node(
            child,
            frame,
            asset,
            stylesheet,
            marker,
            origin,
            in_position_block,
        );
    }
}

fn add_style(css: &str, html: &mut String) {
    html.push_str("<style>");
    // Style contents are raw text in HTML. A CSS escape preserves authored
    // strings while preventing a stylesheet from closing its style element.
    html.push_str(&css.replace('<', "\\3C "));
    html.push_str("</style>");
}

pub(super) fn clean_css(
    css: &str,
    asset: &mut impl FnMut(&str) -> Option<String>,
    stylesheet: &mut impl FnMut(&str) -> Option<String>,
) -> String {
    let mut parser = Parser::new(css);
    let mut changes = Vec::<(usize, usize, String)>::new();
    if css_tokens(&mut parser, &mut changes, asset, stylesheet).is_err() {
        return String::new();
    }
    let mut output = css.to_owned();
    for (start, end, replacement) in changes.into_iter().rev() {
        output.replace_range(start..end, &replacement);
    }
    output
}

fn css_tokens<'i>(
    parser: &mut Parser<'i>,
    changes: &mut Vec<(usize, usize, String)>,
    asset: &mut impl FnMut(&str) -> Option<String>,
    stylesheet: &mut impl FnMut(&str) -> Option<String>,
) -> Result<(), cssparser::ParseError<()>> {
    while !parser.is_exhausted() {
        let start = parser.position().byte_index();
        let token = parser.next_including_whitespace_and_comments()?.clone();
        let url = match token {
            Token::AtKeyword(at) if at.eq_ignore_ascii_case("import") => {
                let replacement: String = parser
                    .parse_until_after(
                        Delimiter::Semicolon,
                        |rule| -> Result<_, cssparser::ParseError<()>> {
                            let url = rule.expect_url_or_string()?.to_string();
                            let rest = rule.position();
                            while rule.next_including_whitespace_and_comments().is_ok() {}
                            let condition = rule.slice_from(rest).trim();
                            let css = stylesheet(&url).unwrap_or_default();
                            if condition.is_empty() || css.is_empty() {
                                Ok(css)
                            } else {
                                Ok(format!("@media {condition}{{{css}}}"))
                            }
                        },
                    )
                    .unwrap_or_default();
                changes.push((start, parser.position().byte_index(), replacement));
                None
            }
            Token::UnquotedUrl(url) => Some(url.to_string()),
            Token::Function(name) if name.eq_ignore_ascii_case("url") => {
                Some(parser.parse_nested_block(|value| Ok(value.expect_string()?.to_string()))?)
            }
            Token::CurlyBracketBlock
            | Token::SquareBracketBlock
            | Token::ParenthesisBlock
            | Token::Function(_) => {
                parser
                    .parse_nested_block(|nested| css_tokens(nested, changes, asset, stylesheet))?;
                None
            }
            Token::BadUrl(_) => Some(String::new()),
            _ => None,
        };
        if let Some(url) = url {
            let replacement = if url.starts_with('#') {
                url
            } else {
                asset(&url)
                    .filter(|data| data.starts_with("data:"))
                    .unwrap_or_else(|| "data:,".to_owned())
            };
            let mut quoted = String::new();
            cssparser::serialize_string(&replacement, &mut quoted).expect("writing to a string");
            changes.push((
                start,
                parser.position().byte_index(),
                format!("url({quoted})"),
            ));
        }
    }
    Ok(())
}

fn local_link(target: &str) -> bool {
    if target.starts_with('#') {
        return target.len() > 1;
    }
    let path = target.split('#').next().unwrap();
    path.ends_with(".html") && !path.contains(['/', '\\', ':', '?'])
}

fn block_element(tag: &str) -> bool {
    matches!(
        tag,
        "h1" | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "p"
            | "li"
            | "pre"
            | "tr"
            | "figure"
            | "figcaption"
            | "blockquote"
            | "dd"
            | "dt"
            | "hr"
            | "svg"
    )
}

fn safe_html(tag: &str) -> bool {
    block_element(tag)
        || matches!(
            tag,
            "html"
                | "head"
                | "body"
                | "a"
                | "abbr"
                | "article"
                | "aside"
                | "audio"
                | "b"
                | "br"
                | "caption"
                | "cite"
                | "code"
                | "col"
                | "colgroup"
                | "dd"
                | "del"
                | "details"
                | "div"
                | "dl"
                | "dt"
                | "em"
                | "footer"
                | "header"
                | "i"
                | "img"
                | "kbd"
                | "main"
                | "mark"
                | "ol"
                | "q"
                | "s"
                | "samp"
                | "section"
                | "small"
                | "source"
                | "span"
                | "strong"
                | "sub"
                | "summary"
                | "sup"
                | "table"
                | "tbody"
                | "td"
                | "tfoot"
                | "th"
                | "thead"
                | "time"
                | "u"
                | "ul"
                | "var"
                | "video"
                | "wbr"
        )
}

fn safe_svg(tag: &str) -> bool {
    matches!(
        tag,
        "svg"
            | "g"
            | "defs"
            | "path"
            | "use"
            | "symbol"
            | "clipPath"
            | "mask"
            | "line"
            | "rect"
            | "circle"
            | "ellipse"
            | "polygon"
            | "polyline"
            | "text"
            | "tspan"
            | "linearGradient"
            | "radialGradient"
            | "stop"
            | "pattern"
            | "image"
            | "metadata"
            | "title"
            | "desc"
    )
}

fn safe_attribute(key: &str, svg: bool) -> bool {
    key.starts_with("aria-")
        || matches!(
            key,
            "class"
                | "title"
                | "lang"
                | "dir"
                | "role"
                | "alt"
                | "width"
                | "height"
                | "hidden"
                | "colspan"
                | "rowspan"
                | "scope"
                | "span"
                | "start"
                | "open"
                | "controls"
                | "muted"
                | "loop"
                | "preload"
                | "datetime"
                | "data-ref"
                | "data-slide"
                | "data-fixed-frame"
        )
        || svg
            && matches!(
                key,
                "viewBox"
                    | "preserveAspectRatio"
                    | "transform"
                    | "x"
                    | "y"
                    | "x1"
                    | "x2"
                    | "y1"
                    | "y2"
                    | "cx"
                    | "cy"
                    | "dx"
                    | "dy"
                    | "r"
                    | "rx"
                    | "ry"
                    | "d"
                    | "points"
                    | "stroke-width"
                    | "stroke-linecap"
                    | "stroke-linejoin"
                    | "stroke-dasharray"
                    | "stroke-opacity"
                    | "fill-opacity"
                    | "fill-rule"
                    | "clip-rule"
                    | "opacity"
                    | "focusable"
                    | "offset"
                    | "stop-color"
                    | "stop-opacity"
                    | "gradientUnits"
                    | "gradientTransform"
                    | "patternUnits"
                    | "patternTransform"
                    | "text-anchor"
            )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_derived_local_link_and_allowed_resources_survive() {
        let markup = r##"<style>p{background:url(mark.png)} @import "foreign.css";</style>
            <meta http-equiv=refresh content="0;url=https://invalid.test">
            <script>globalThis.leak()</script><base href="https://invalid.test">
            <p id="a" data-preview-block="attacker" onclick="leak()">Text
            <a href="#a" target="_top"><strong>Nested</strong></a>
            <a href="https://invalid.test" target="_top">External</a>
            <img src="mark.png" srcset="https://invalid.test 2x">
            <svg><defs><path id="glyph" d="M 0 0"></path></defs>
            <use href="#glyph"></use><foreignObject><p>escape</p></foreignObject></svg>
            </p>"##;
        let frame = clean(
            markup,
            None,
            |url| (url == "mark.png").then(|| "data:image/png;base64,AAAA".into()),
            |_| None,
        );
        assert!(
            frame
                .html
                .contains("background:url(\"data:image/png;base64,AAAA\")")
        );
        assert!(
            frame
                .html
                .contains("data-preview-link=\"l0\" tabindex=\"0\" role=\"link\"><strong>Nested")
        );
        assert!(frame.html.contains("<use href=\"#glyph\">"));
        assert_eq!(frame.links["l0"], "#a");
        for stripped in [
            "attacker",
            "onclick",
            "leak()",
            "<script",
            "<meta",
            "<base",
            "target=",
            "srcset=",
            "foreignObject",
            "foreign.css",
        ] {
            assert!(!frame.html.contains(stripped), "retained {stripped}");
        }
    }
}
