use crate::{Block, HTML_ATTR, HTML_TAG, Publication, escape, scalar};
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

static CLASS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\sclass\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());
static ALT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\salt\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());
static CAPTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<figcaption(?:\s[^>]*)?>(.*?)</figcaption>").unwrap());
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
static FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([\w-]+)\}").unwrap());
static REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r##"<a class="ref-([\w-]+)" href="#([^"]+)"></a>"##).unwrap());
static FULL_PAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)^\s*<figure\b[^>]*\bclass="[^"]*\bfullpage\b"#).unwrap());

pub(crate) fn build_targets(blocks: &[Block]) -> BTreeMap<String, Target> {
    let mut targets = BTreeMap::new();
    let mut counters = Counters::default();
    for (block, fragment) in blocks.iter().enumerate() {
        for tag in HTML_TAG.captures_iter(&fragment.html) {
            let Some(name) = tag.get(1) else {
                continue;
            };
            let name = name.as_str().to_lowercase();
            let open = tag.get(0).unwrap();
            let classes = CLASS
                .captures(open.as_str())
                .and_then(|c| c.iter().skip(1).flatten().next())
                .map_or("", |m| m.as_str());
            let class = |name| classes.split_whitespace().any(|c| c == name);
            let id = HTML_ATTR
                .captures_iter(open.as_str())
                .find(|c| c[1].eq_ignore_ascii_case("id"))
                .and_then(|c| c.iter().skip(2).flatten().next())
                .map(|m| m.as_str());
            match name.as_str() {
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
                let remainder = &fragment.html[open.end()..];
                let closing = format!("</{name}>");
                let content = remainder.split_once(&closing).map_or("", |(body, _)| body);
                let text = match name.as_str() {
                    "img" => ALT
                        .captures(open.as_str())
                        .and_then(|c| c.iter().skip(1).flatten().next())
                        .map_or("", |m| m.as_str()),
                    "figure" => CAPTION
                        .captures(content)
                        .and_then(|c| c.get(1))
                        .map_or("", |m| m.as_str()),
                    _ => content,
                };
                targets.entry(id.into()).or_insert_with(|| Target {
                    block,
                    counters,
                    text: TAG.replace_all(text, "").trim().into(),
                });
            }
        }
    }
    targets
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
        let html = REF.replace_all(&block.html, |c: &regex::Captures| {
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
    !TAG.replace_all(&block.html, "").trim().is_empty()
        || HTML_TAG.captures_iter(&block.html).any(|tag| {
            tag.get(1).is_some_and(|name| {
                matches!(
                    name.as_str().to_ascii_lowercase().as_str(),
                    "img" | "svg" | "audio" | "video" | "hr" | "iframe" | "object"
                )
            })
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
