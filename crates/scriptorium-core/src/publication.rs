use crate::{Block, Publication, escape, html, scalar};
use regex::Regex;
use std::{collections::BTreeMap, sync::LazyLock};

/// Display counters at an anchor, in publication order.
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub struct Counters {
    pub chapter: usize,
    pub section: usize,
    pub part: usize,
    pub figure: usize,
    pub audio: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    pub block: usize,
    pub counters: Counters,
    pub text: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Unit {
    pub id: Option<String>,
    pub blocks: Vec<usize>,
}

static FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([\w-]+)\}").unwrap());
static REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r##"<a class="ref-([\w-]+)" href="#([^"]+)"></a>"##).unwrap());
static FULL_PAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)^\s*<figure\b[^>]*\bclass="[^"]*\bfullpage\b"#).unwrap());

pub(crate) fn build_targets(blocks: &[Block]) -> BTreeMap<String, Target> {
    let mut targets = BTreeMap::new();
    let mut counters = Counters::default();
    for (block, fragment) in blocks.iter().enumerate() {
        let tokens: Vec<_> = html::tokens(&fragment.html).collect();
        for (i, token) in tokens.iter().enumerate() {
            let html5gum::Token::StartTag(tag) = token else {
                continue;
            };
            let name = html::text(&tag.name);
            let classes = html::attr(tag, b"class").unwrap_or_default();
            let class = |name| classes.split_ascii_whitespace().any(|c| c == name);
            let id = html::attr(tag, b"id");
            match name {
                "h1" if class("part") => counters.part += 1,
                "h1" if !class("unnumbered") => {
                    counters.chapter += 1;
                    counters.section = 0;
                }
                "h2" => counters.section += 1,
                "figure" if id.is_some_and(|id| id.starts_with("fig-")) => counters.figure += 1,
                "figure" if id.is_some_and(|id| id.starts_with("aud-")) => counters.audio += 1,
                _ => {}
            }
            if let Some(id) = id {
                let body = &tokens[i + 1..];
                let text = if name == "img" {
                    html::attr(tag, b"alt").unwrap_or_default().to_owned()
                } else {
                    label(body, &tag.name)
                };
                targets.entry(id.into()).or_insert_with(|| Target {
                    block,
                    counters,
                    text: escape(text.trim()),
                });
            }
        }
    }
    targets
}

fn label(tokens: &[html5gum::Token<usize>], name: &[u8]) -> String {
    use html5gum::Token::{EndTag, StartTag, String as Text};

    let Some(end) = tokens
        .iter()
        .position(|token| matches!(token, EndTag(tag) if tag.name.as_slice() == name))
    else {
        return String::new();
    };
    let mut body = &tokens[..end];
    if name == b"figure" {
        let Some(start) = body.iter().position(
            |token| matches!(token, StartTag(tag) if tag.name.as_slice() == b"figcaption"),
        ) else {
            return String::new();
        };
        body = &body[start + 1..];
        if let Some(end) = body
            .iter()
            .position(|token| matches!(token, EndTag(tag) if tag.name.as_slice() == b"figcaption"))
        {
            body = &body[..end];
        }
    }
    body.iter()
        .filter_map(|token| match token {
            Text(text) => Some(html::text(text)),
            _ => None,
        })
        .collect()
}

pub(crate) fn resolve_screen_refs(publication: &mut Publication) {
    let theme = publication
        .theme
        .metadata
        .get("html-refs")
        .and_then(serde_yaml::Value::as_mapping);
    let local = publication
        .metadata
        .get("html-refs")
        .and_then(serde_yaml::Value::as_mapping);
    for block in &mut publication.blocks {
        if !REF.is_match(&block.html) {
            continue;
        }
        let openings = html::tag_starts(&block.html, b"a");
        let html = REF.replace_all(&block.html, |c: &regex::Captures| {
            let whole = c.get(0).unwrap();
            if !openings.contains(&whole.start()) {
                return whole.as_str().to_owned();
            }
            let kind = &c[1];
            let id = &c[2];
            let Some(target) = publication.targets.get(id) else {
                publication
                    .warnings
                    .push(format!("unresolved reference @{id}"));
                return c[0].to_owned();
            };
            let format = local
                .and_then(|m| m.get(kind))
                .or_else(|| theme.and_then(|m| m.get(kind)))
                .and_then(serde_yaml::Value::as_str)
                .unwrap_or("{text}");
            let text = FIELD.replace_all(format, |f: &regex::Captures| match &f[1] {
                "chapter" => target.counters.chapter.to_string(),
                "section" => target.counters.section.to_string(),
                "part" => target.counters.part.to_string(),
                "figure" => target.counters.figure.to_string(),
                "audio" => target.counters.audio.to_string(),
                "text" => target.text.clone(),
                key => {
                    let fallback = key.replace("-ref-", "-");
                    let value = publication
                        .metadata
                        .get(key)
                        .or_else(|| publication.metadata.get(fallback));
                    escape(
                        value
                            .map(scalar)
                            .as_deref()
                            .unwrap_or("")
                            .trim_matches(['"', '\'']),
                    )
                }
            });
            format!("<a class=\"ref-{kind}\" href=\"#{id}\">{}</a>", text.trim())
        });
        block.html = html.into_owned();
    }
}

fn visible(block: &Block) -> bool {
    if block.heading.is_some() || block.master.is_some() {
        return true;
    }
    if block.contents.is_some() || block.page_break {
        return false;
    }
    html::tokens(&block.html).any(|token| match token {
        html5gum::Token::String(text) => !html::text(&text).trim().is_empty(),
        html5gum::Token::StartTag(tag) => matches!(
            tag.name.as_slice(),
            b"img" | b"svg" | b"audio" | b"video" | b"hr" | b"iframe" | b"object"
        ),
        _ => false,
    })
}

impl Publication {
    /// Divide the emitted blocks at reader headings. Generated contents never
    /// affect adjacency. Empty ranges are omitted for preview selection.
    pub fn units(&self) -> Vec<Unit> {
        let level = if self
            .blocks
            .iter()
            .any(|b| b.heading.as_ref().is_some_and(|h| h.level == 1))
        {
            1
        } else {
            2
        };
        let kept: Vec<_> = self
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b.contents.is_none() && (b.page_break || visible(b)))
            .collect();
        let mut units = Vec::new();
        let mut current = Unit::default();
        for (i, &(index, block)) in kept.iter().enumerate() {
            let heading = block.heading.as_ref().filter(|h| h.level == level);
            let opener = |b: &Block| b.master.is_some() || FULL_PAGE.is_match(&b.html);
            let attaches = opener(block)
                && kept.get(i + 1).is_some_and(|(_, next)| {
                    next.heading.as_ref().is_some_and(|h| h.level == level)
                });
            let attached = heading.is_some() && i > 0 && opener(kept[i - 1].1);
            if (attaches || (heading.is_some() && !attached))
                && current.blocks.iter().any(|&i| visible(&self.blocks[i]))
            {
                units.push(std::mem::take(&mut current));
            }
            if let Some(heading) = heading {
                current.id = Some(heading.id.clone());
            }
            current.blocks.push(index);
        }
        if current.blocks.iter().any(|&i| visible(&self.blocks[i])) {
            units.push(current);
        }
        units
    }
}
