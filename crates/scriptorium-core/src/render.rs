use crate::{
    Block, Code, Heading, Input, Origin, Publication, Result, Theme, escape, scalar, scan, template,
};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};
use regex::Regex;
use serde_yaml::{Mapping, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::LazyLock,
};
use syntect::{
    html::{ClassStyle, ClassedHTMLGenerator},
    parsing::SyntaxSet,
};

static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s_]+").unwrap());
static REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@(fig|tbl|sec|eq|lst|thm|chap|aud)-([\w-]+)").unwrap());
static PERCENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?u)\d+(?:[.,]\d+)?%[,.;:!?)\]»”’]+").unwrap());
static INLINE_ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\{([^{}\n]*)\}").unwrap());
static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

const MARKDOWN_OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_MATH)
    .union(Options::ENABLE_HEADING_ATTRIBUTES)
    .union(Options::ENABLE_STRIKETHROUGH);

pub(crate) type AssetOrigins = BTreeMap<(Vec<u8>, Vec<u8>, String), Origin>;

#[derive(Default)]
struct AssetMarkup {
    html: String,
    spans: Vec<(usize, usize, bool)>,
}

impl AssetMarkup {
    fn push(&mut self, html: &str, source: usize, raw: bool) {
        self.spans.push((self.html.len(), source, raw));
        self.html.push_str(html);
        self.html.push(' ');
    }

    fn source(&self, tag: usize, attribute: usize) -> usize {
        let span = self.spans.partition_point(|(start, _, _)| *start <= tag);
        let (start, source, raw) = self.spans[span - 1];
        source + if raw { attribute - start } else { 0 }
    }
}

#[derive(Default)]
pub(crate) struct RenderedBlock {
    pub block: Block,
    pub asset_origins: AssetOrigins,
}

impl From<Block> for RenderedBlock {
    fn from(block: Block) -> Self {
        Self {
            block,
            ..Self::default()
        }
    }
}

pub(crate) struct Compiler<'a> {
    input: &'a Input,
    prepared: &'a crate::prepare::Prepared,
    definitions: &'a pulldown_cmark::RefDefs<'a>,
    theme: &'a Theme,
    meta: &'a Mapping,
    warnings: &'a mut Vec<String>,
    math: Option<rquickjs::Context>,
    formula_count: usize,
    formulas: BTreeMap<(bool, String), String>,
    ids: BTreeSet<String>,
    cursors: BTreeMap<String, usize>,
    pub code: Vec<Code>,
    pub markers: &'a BTreeMap<(usize, usize), String>,
    execution: crate::execute::Evaluation<'a>,
    output: Option<RenderedBlock>,
}

static EMPTY_MARKERS: BTreeMap<(usize, usize), String> = BTreeMap::new();

impl<'a> Compiler<'a> {
    pub fn new(
        input: &'a Input,
        prepared: &'a crate::prepare::Prepared,
        definitions: &'a pulldown_cmark::RefDefs<'a>,
        theme: &'a Theme,
        meta: &'a Mapping,
        warnings: &'a mut Vec<String>,
        execution: crate::execute::Evaluation<'a>,
    ) -> Self {
        Self {
            input,
            prepared,
            definitions,
            theme,
            meta,
            warnings,
            math: None,
            formula_count: 0,
            formulas: BTreeMap::new(),
            ids: BTreeSet::new(),
            cursors: BTreeMap::new(),
            code: Vec::new(),
            markers: &EMPTY_MARKERS,
            execution,
            output: None,
        }
    }

    pub fn finish_execution(&mut self) -> Result<Vec<serde_json::Value>> {
        self.execution.finish()?;
        Ok(self.execution.evidence())
    }

    pub fn blocks(
        &mut self,
        text: &str,
        offset: usize,
        level_offset: u8,
        scoped: bool,
    ) -> Result<Vec<RenderedBlock>> {
        let mut blocks = Vec::new();
        for node in scan::scan(text) {
            let origin = self.prepared.origin(
                self.input,
                offset + node.range.start..offset + node.range.end,
            );
            match node.kind {
                scan::Kind::Break => {
                    self.execution.reset();
                    blocks.push(
                        Block {
                            page_break: true,
                            origin,
                            ..Block::default()
                        }
                        .into(),
                    );
                }
                scan::Kind::Component(info, content, start) => {
                    let (name, mods, attrs) = scan::attributes(info);
                    if name == "checkpoint" {
                        if let Some(markup) = origin.as_ref().and_then(|origin| {
                            self.markers.get(&(origin.occurrence, origin.first_line))
                        }) {
                            blocks.push(
                                Block {
                                    html: markup.clone(),
                                    origin,
                                    keep: true,
                                    ..Block::default()
                                }
                                .into(),
                            );
                        }
                        continue;
                    }
                    if name == "toc" {
                        blocks.push(
                            Block {
                                contents: Some(
                                    attrs
                                        .get("title")
                                        .map(scalar)
                                        .unwrap_or_else(|| "Contents".into()),
                                ),
                                origin,
                                ..Block::default()
                            }
                            .into(),
                        );
                        continue;
                    }
                    let hint = self.theme.hints.get(name);
                    let offset_hint = hint
                        .and_then(|m| m.get("heading_offset"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        .min(6) as u8;
                    let scoped_hint = hint
                        .and_then(|m| m.get("scoped"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let children = self.blocks(
                        content,
                        offset + start,
                        level_offset.saturating_add(offset_hint),
                        scoped || scoped_hint,
                    )?;
                    if matches!(name, "tinted" | "group") {
                        blocks.extend(children);
                        continue;
                    }
                    let master = hint.and_then(|m| m.get("master")).and_then(Value::as_str);
                    let keep = hint
                        .and_then(|m| m.get("keep_together"))
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let mut props = self.meta.clone();
                    props.extend(attrs.clone());
                    for (key, value) in &attrs {
                        props.insert(format!("attr.{}", scalar(key)).into(), value.clone());
                    }
                    props
                        .entry("variant".into())
                        .or_insert_with(|| mods.join(" ").into());
                    let child_html: String =
                        children.iter().map(|b| b.block.html.as_str()).collect();
                    let trimmed = child_html.trim();
                    let inner = trimmed
                        .strip_prefix("<p>")
                        .and_then(|s| s.strip_suffix("</p>"))
                        .filter(|s| !s.contains("</p>"))
                        .unwrap_or(trimmed);
                    props.insert("content".into(), inner.into());
                    let html = if let Some(master) = master {
                        template(
                            self.theme
                                .masters
                                .get(master)
                                .map_or("{{content}}", String::as_str),
                            &props,
                        )
                    } else if let Some(layout) = self.theme.components.get(name) {
                        template(layout, &props)
                    } else {
                        let classes = std::iter::once(name)
                            .chain(mods.iter().map(String::as_str))
                            .collect::<Vec<_>>()
                            .join(" ");
                        format!("<div class=\"{}\">{child_html}</div>", escape(&classes))
                    };
                    let mut asset_origins = AssetOrigins::new();
                    for child in children {
                        for (key, origin) in child.asset_origins {
                            asset_origins.entry(key).or_insert(origin);
                        }
                    }
                    blocks.push(RenderedBlock {
                        block: Block {
                            html,
                            source_range: self.prepared.raw_range(
                                self.input,
                                offset + node.range.start..offset + node.range.end,
                            ),
                            master: master.map(str::to_owned),
                            keep,
                            origin,
                            ..Block::default()
                        },
                        asset_origins,
                    });
                }
                scan::Kind::Markdown(markdown) => {
                    let base = offset + node.range.start;
                    let mut depth = 0;
                    let mut start = 0;
                    let mut events = Vec::new();
                    let definitions = self.definitions;
                    let callback = |link: pulldown_cmark::BrokenLink<'_>| {
                        definitions.get(&link.reference).map(|d| {
                            (
                                d.dest.to_string().into(),
                                d.title
                                    .as_ref()
                                    .map(ToString::to_string)
                                    .unwrap_or_default()
                                    .into(),
                            )
                        })
                    };
                    let source = crate::html::markdown_input(markdown, MARKDOWN_OPTIONS);
                    let input = crate::math_syntax::mask_math(&source, MARKDOWN_OPTIONS);
                    let parser = Parser::new_with_broken_link_callback(
                        &input.text,
                        MARKDOWN_OPTIONS,
                        Some(callback),
                    );
                    for (mut event, range) in parser.into_offset_iter() {
                        event = input.restore(event);
                        if matches!(event, Event::Html(_))
                            && source[range.clone()] != markdown[range.clone()]
                        {
                            event = Event::Html(markdown[range.clone()].into());
                        }
                        if events.is_empty() {
                            start = range.start;
                        }
                        match event {
                            Event::Start(_) => depth += 1,
                            Event::End(_) => depth -= 1,
                            _ => {}
                        }
                        let end = range.end;
                        events.push((event, range));
                        if depth == 0 {
                            if let Some(block) = self.markdown(
                                &events,
                                markdown,
                                base,
                                start..end,
                                level_offset,
                                scoped,
                            )? {
                                blocks.push(block);
                            }
                            blocks.extend(self.output.take());
                            events.clear();
                        }
                    }
                }
            }
        }
        Ok(blocks)
    }

    fn markdown(
        &mut self,
        events: &[(Event<'_>, Range<usize>)],
        text: &str,
        base: usize,
        span: Range<usize>,
        level_offset: u8,
        scoped: bool,
    ) -> Result<Option<RenderedBlock>> {
        let origin = self
            .prepared
            .origin(self.input, base + span.start..base + span.end);
        // Pulldown starts an indented code block after its structural indent.
        let source_start = if matches!(
            events[0].0,
            Event::Start(Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Indented))
        ) {
            text[..span.start].rfind('\n').map_or(0, |at| at + 1)
        } else {
            span.start
        };
        let mut block = Block {
            source_range: self
                .prepared
                .raw_range(self.input, base + source_start..base + span.end),
            origin,
            ..Block::default()
        };
        let mut asset_origins = AssetOrigins::new();
        match &events[0].0 {
            Event::Start(Tag::CodeBlock(kind)) => {
                let info = match kind {
                    pulldown_cmark::CodeBlockKind::Fenced(info) => info.as_ref(),
                    _ => "",
                };
                let source = events
                    .iter()
                    .filter_map(|(e, _)| match e {
                        Event::Text(s) => Some(s.as_ref()),
                        _ => None,
                    })
                    .collect::<String>();
                let source = source.strip_suffix('\n').unwrap_or(&source).to_owned();
                let stem = block
                    .origin
                    .as_ref()
                    .and_then(|origin| self.input.sources[origin.occurrence].path.file_stem())
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("doc");
                let code = Code::parse(info, source, block.origin.clone(), stem);
                let mut label = String::new();
                if let Some(target) = &code.export {
                    let cursor = self.cursors.entry(target.clone()).or_default();
                    let start = *cursor + 1;
                    *cursor += if code.source.is_empty() {
                        0
                    } else {
                        code.source.split('\n').count()
                    };
                    label = format!(
                        "<span class=\"code-file\">{} · L{start}–{cursor}</span>",
                        escape(target)
                    );
                } else if let Some(title) = &code.title {
                    label = format!("<span class=\"code-file\">{}</span>", escape(title));
                }
                let output = if code.run {
                    Some(self.execution.run(&code, self.input, self.warnings)?)
                } else {
                    None
                };
                if code.echo || (code.run && self.execution.omitted()) {
                    let mut html = escape(&code.source);
                    if let Some(syntax) = SYNTAX.find_syntax_by_token(&code.language) {
                        let mut generator = ClassedHTMLGenerator::new_with_class_style(
                            syntax,
                            &SYNTAX,
                            ClassStyle::SpacedPrefixed { prefix: "syntax-" },
                        );
                        for line in format!("{}\n", code.source).split_inclusive('\n') {
                            generator.parse_html_for_line_which_includes_newline(line)?;
                        }
                        html = generator.finalize();
                    }
                    let lang = if code.language.is_empty() {
                        String::new()
                    } else {
                        format!(" data-lang=\"{}\"", escape(&code.language))
                    };
                    block.html = format!(
                        "<div class=\"codeblock\"{lang}>{label}<span class=\"code-src\"><pre class=\"hl\"><code>{html}</code></pre></span></div>"
                    );
                }
                if let Some(output) = output {
                    if !output.is_empty() {
                        let output_source = crate::html::markdown_input(&output, MARKDOWN_OPTIONS);
                        let parsed =
                            crate::math_syntax::mask_math(&output_source, MARKDOWN_OPTIONS);
                        let events = Parser::new_ext(&parsed.text, MARKDOWN_OPTIONS)
                            .into_offset_iter()
                            .map(|(event, range)| {
                                let event = parsed.restore(event);
                                if matches!(event, Event::Html(_))
                                    && output_source[range.clone()] != output[range.clone()]
                                {
                                    (Event::Html(output[range.clone()].into()), range)
                                } else {
                                    (event, range)
                                }
                            })
                            .collect::<Vec<_>>();
                        let html =
                            self.fragment(&events, &output, None, &mut AssetOrigins::new())?;
                        self.output = Some(
                            Block {
                                html,
                                origin: block.origin.clone(),
                                ..Block::default()
                            }
                            .into(),
                        );
                    }
                }
                block.code = Some(self.code.len());
                self.code.push(code);
                return Ok(Some(block.into()));
            }
            Event::Start(Tag::Heading {
                level, id, classes, ..
            }) => {
                let level = (*level as u8 + level_offset).min(6);
                let label: String = events
                    .iter()
                    .filter_map(|(e, range)| match e {
                        Event::Text(s) | Event::Code(s) => Some(s.to_string()),
                        Event::InlineMath(_) => {
                            Some(crate::math_syntax::inner(text, range, false).into_owned())
                        }
                        _ => None,
                    })
                    .collect();
                let slug: String = label
                    .to_lowercase()
                    .chars()
                    .filter(|c| c.is_alphanumeric() || c.is_whitespace() || matches!(c, '_' | '-'))
                    .collect();
                let slug = SLUG.replace_all(slug.trim(), "-");
                let key = id
                    .as_deref()
                    .unwrap_or(if slug.is_empty() { "sec" } else { &slug });
                let mut unique = key.to_owned();
                let mut duplicate = 2;
                while !self.ids.insert(unique.clone()) {
                    unique = format!("{key}-{duplicate}");
                    duplicate += 1;
                }
                let mut classes: Vec<String> = classes.iter().map(ToString::to_string).collect();
                if scoped {
                    classes.push("unlisted".into());
                }
                let inner = self.fragment(
                    &events[1..events.len() - 1],
                    text,
                    Some(base),
                    &mut asset_origins,
                )?;
                let attrs = if classes.is_empty() {
                    String::new()
                } else {
                    format!(" class=\"{}\"", escape(&classes.join(" ")))
                };
                block.html = format!(
                    "<h{level} id=\"{}\"{attrs}>{inner}</h{level}>\n",
                    escape(&unique)
                );
                block.heading = Some(Heading {
                    level,
                    id: unique,
                    label,
                    explicit: id.is_some(),
                    classes,
                });
                return Ok(Some(RenderedBlock {
                    block,
                    asset_origins,
                }));
            }
            _ => {}
        }
        if events.len() == 3
            && matches!(events[0].0, Event::Start(Tag::Paragraph))
            && matches!(events[1].0, Event::DisplayMath(_))
            && matches!(events[2].0, Event::End(TagEnd::Paragraph))
        {
            let tex = crate::math_syntax::inner(text, &events[1].1, true);
            block.html = self.math(&tex, true)?;
        } else {
            if matches!(events[0].0, Event::Start(Tag::HtmlBlock)) {
                self.record_assets(
                    &text[span.clone()],
                    |_, at| base + span.start + at,
                    &mut asset_origins,
                );
                block.html = self.fragment(events, text, Some(base), &mut AssetOrigins::new())?;
            } else {
                block.html = self.fragment(events, text, Some(base), &mut asset_origins)?;
            }
        }
        if block.html.trim().is_empty() {
            Ok(None)
        } else {
            Ok(Some(RenderedBlock {
                block,
                asset_origins,
            }))
        }
    }

    fn record_assets(
        &self,
        html: &str,
        source: impl Fn(usize, usize) -> usize,
        origins: &mut AssetOrigins,
    ) {
        for tag in crate::html::start_tags(html) {
            for (key, value) in &tag.attributes {
                if crate::html::asset_attribute(&tag.name, key) {
                    let at = source(tag.span.start, value.span.start);
                    if let Some(origin) = self.prepared.origin(self.input, at..at + 1) {
                        origins
                            .entry((
                                tag.name.to_vec(),
                                key.to_vec(),
                                crate::html::text(value).into(),
                            ))
                            .or_insert(origin);
                    }
                }
            }
        }
    }

    fn fragment(
        &mut self,
        events: &[(Event<'_>, Range<usize>)],
        text: &str,
        base: Option<usize>,
        origins: &mut AssetOrigins,
    ) -> Result<String> {
        let mut output = Vec::new();
        let mut markup = AssetMarkup::default();
        let mut index = 0;
        let mut link_depth = 0;
        let mut emphasis = Vec::new();
        while let Some((event, range)) = events.get(index) {
            index += 1;
            match event {
                Event::Start(Tag::Link { .. }) => {
                    link_depth += 1;
                    output.push(event.clone().into_static());
                }
                Event::End(TagEnd::Link) => {
                    link_depth -= 1;
                    output.push(event.clone().into_static());
                }
                Event::Start(Tag::Image {
                    dest_url, title, ..
                }) => {
                    let close = events[index..]
                        .iter()
                        .position(|(event, _)| matches!(event, Event::End(TagEnd::Image)));
                    let Some(close) = close.map(|i| index + i) else {
                        continue;
                    };
                    let alt = events[index..close]
                        .iter()
                        .filter_map(|(event, _)| match event {
                            Event::Text(text) | Event::Code(text) => Some(text.as_ref()),
                            _ => None,
                        })
                        .collect::<String>();
                    index = close + 1;
                    let image_end = events[close].1.end;
                    let mut attrs = String::new();
                    let mut id = String::new();
                    let mut remaining = "";
                    if let Some(matches) = INLINE_ATTR.captures(&text[image_end..]) {
                        let raw_attr = matches[0].len();
                        let token = format!("asset {{{}}}", &matches[1]);
                        let (_, classes, properties) = scan::attributes(&token);
                        if !classes.is_empty() {
                            attrs.push_str(&format!(" class=\"{}\"", escape(&classes.join(" "))));
                        }
                        for (key, value) in &properties {
                            let name = scalar(key);
                            if name == "id" {
                                id = scalar(value);
                            }
                            attrs.push_str(&format!(
                                " {}=\"{}\"",
                                escape(&name),
                                escape(&scalar(value))
                            ));
                        }
                        let after = image_end + raw_attr;
                        while let Some((Event::Text(_), span)) = events.get(index) {
                            if span.start >= after {
                                break;
                            }
                            index += 1;
                            if span.end > after {
                                remaining = &text[after..span.end];
                                break;
                            }
                        }
                    }
                    let source = escape(dest_url);
                    let alt = escape(&alt);
                    let ext = dest_url
                        .split(['?', '#'])
                        .next()
                        .unwrap_or("")
                        .rsplit('.')
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let rendered = if matches!(
                        ext.as_str(),
                        "mp3" | "wav" | "ogg" | "m4a" | "flac" | "aac" | "opus" | "webm"
                    ) {
                        let standalone = output.len() == 1
                            && matches!(output[0], Event::Start(Tag::Paragraph))
                            && matches!(
                                events.get(index),
                                Some((Event::End(TagEnd::Paragraph), _))
                            )
                            && remaining.is_empty();
                        if standalone {
                            output.pop();
                            index += 1;
                            let id = if id.is_empty() {
                                String::new()
                            } else {
                                format!(" id=\"{}\"", escape(&id))
                            };
                            let caption = if alt.is_empty() {
                                String::new()
                            } else {
                                format!("<figcaption>{alt}</figcaption>")
                            };
                            format!(
                                "<figure class=\"audio\"{id}><audio controls preload=\"none\" src=\"{source}\"></audio>{caption}</figure>\n"
                            )
                        } else {
                            let title = if alt.is_empty() {
                                String::new()
                            } else {
                                format!(" title=\"{alt}\"")
                            };
                            format!(
                                "<audio controls preload=\"none\" src=\"{source}\"{title}></audio>"
                            )
                        }
                    } else {
                        let title = if title.is_empty() {
                            String::new()
                        } else {
                            format!(" title=\"{}\"", escape(title))
                        };
                        format!("<img src=\"{source}\" alt=\"{alt}\"{title}{attrs} />")
                    };
                    if let Some(base) = base {
                        markup.push(&rendered, base + range.start, false);
                    }
                    output.push(Event::Html(rendered.into()));
                    if !remaining.is_empty() {
                        output.push(Event::Text(remaining.to_owned().into()));
                    }
                }
                Event::Start(Tag::Emphasis | Tag::Strong) => {
                    emphasis.push((output.len(), range.start));
                    output.push(event.clone().into_static());
                }
                Event::End(TagEnd::Emphasis | TagEnd::Strong) => {
                    if let Some((start, source_start)) = emphasis.pop()
                        && let Some((Event::Text(next), next_range)) = events.get(index)
                        && next_range.start == range.end
                        && next.starts_with(punctuation)
                        && text[source_start..range.end].split_whitespace().count() <= 3
                        && emphasis.is_empty()
                    {
                        let end = next.find(|c| !punctuation(c)).unwrap_or(next.len());
                        output.insert(
                            start,
                            Event::InlineHtml("<span style=\"white-space:nowrap\">".into()),
                        );
                        output.push(event.clone().into_static());
                        output.push(Event::Text(next[..end].to_owned().into()));
                        output.push(Event::InlineHtml("</span>".into()));
                        if end < next.len() {
                            emit_text(&mut output, &next[end..], text, next_range.start + end);
                        }
                        index += 1;
                    } else {
                        output.push(event.clone().into_static());
                    }
                }
                Event::InlineMath(_) | Event::DisplayMath(_) => {
                    let display = matches!(event, Event::DisplayMath(_));
                    let tex = crate::math_syntax::inner(text, range, display);
                    let mut svg = self.math(&tex, display)?;
                    if !display && let Some((Event::Text(next), next_range)) = events.get(index) {
                        let end = next.find(|c: char| !punctuation(c)).unwrap_or(next.len());
                        if end != 0 && range.end == next_range.start {
                            svg = format!(
                                "<span style=\"white-space:nowrap\">{svg}{}</span>",
                                escape(&next[..end])
                            );
                            output.push(Event::Html(svg.into()));
                            if end < next.len() {
                                emit_text(&mut output, &next[end..], text, next_range.start + end);
                            }
                            index += 1;
                            continue;
                        }
                    }
                    output.push(Event::Html(svg.into()));
                }
                Event::InlineHtml(raw) => {
                    if let Some(base) = base {
                        markup.push(raw, base + range.start, true);
                    }
                    output.push(event.clone().into_static());
                }
                Event::Text(value) if link_depth == 0 && &text[range.clone()] == value.as_ref() => {
                    emit_text(&mut output, value, text, range.start);
                }
                _ => output.push(event.clone().into_static()),
            }
        }
        // Preserve the tokenizer state across inline events, including raw-text
        // elements whose contents may look like real tags to the Markdown parser.
        self.record_assets(&markup.html, |tag, attr| markup.source(tag, attr), origins);
        let mut html = String::new();
        html::push_html(&mut html, output.into_iter());
        Ok(crate::html::without_comments(html))
    }

    fn math(&mut self, tex: &str, display: bool) -> Result<String> {
        self.formula_count += 1;
        let key = (display, tex.to_owned());
        if let Some(hit) = self.formulas.get(&key) {
            return Ok(crate::math::scope_ids(hit, self.formula_count));
        }
        if self.math.is_none() {
            let runtime = rquickjs::Runtime::new()?;
            runtime.set_max_stack_size(4 * 1024 * 1024);
            runtime.set_memory_limit(128 * 1024 * 1024);
            let context = rquickjs::Context::full(&runtime)?;
            context
                .with(|ctx| ctx.eval::<(), _>(include_str!("../resources/mathjax_bundle.js")))
                .map_err(|error| format!("initializing packaged MathJax: {error}"))?;
            self.math = Some(context);
        }
        let result = self.math.as_ref().unwrap().with(|ctx| {
            let fun: rquickjs::Function =
                ctx.globals()
                    .get(if display { "render" } else { "renderInline" })?;
            fun.call::<_, String>((tex,))
        });
        let mut svg = match result {
            Ok(svg) if display => crate::math::tagged(&svg)?,
            Ok(svg) => svg,
            Err(error) => {
                self.warnings
                    .push(format!("MathJax could not render formula: {error}"));
                format!("<code class=\"math-err\">{}</code>", escape(tex))
            }
        };
        if display {
            svg = format!("<div class=\"math-display\">{svg}</div>");
        }
        self.formulas.insert(key, svg.clone());
        Ok(crate::math::scope_ids(&svg, self.formula_count))
    }
}

fn emit_text(output: &mut Vec<Event<'static>>, value: &str, text: &str, offset: usize) {
    if text.get(offset..offset + value.len()) != Some(value) {
        output.push(Event::Text(value.to_owned().into()));
        return;
    }
    let mut cursor = 0;
    for c in REF.captures_iter(value) {
        let hit = c.get(0).unwrap();
        let prev = text[..offset + hit.start()].chars().next_back();
        if prev.is_some_and(|c| c == '\\' || c == '_' || c.is_alphanumeric()) {
            continue;
        }
        emit_prose(output, &value[cursor..hit.start()]);
        output.push(Event::Html(
            format!(
                "<a class=\"ref-{}\" href=\"#{}-{}\"></a>",
                &c[1], &c[1], &c[2],
            )
            .into(),
        ));
        cursor = hit.end();
    }
    emit_prose(output, &value[cursor..]);
}

fn emit_prose(output: &mut Vec<Event<'static>>, text: &str) {
    let mut cursor = 0;
    for hit in PERCENT.find_iter(text) {
        output.push(Event::Text(text[cursor..hit.start()].to_owned().into()));
        output.push(Event::InlineHtml(
            format!(
                "<span style=\"white-space:nowrap\">{}</span>",
                escape(hit.as_str())
            )
            .into(),
        ));
        cursor = hit.end();
    }
    output.push(Event::Text(text[cursor..].to_owned().into()));
}

fn punctuation(c: char) -> bool {
    matches!(
        c,
        ',' | '.' | ';' | ':' | ')' | ']' | '!' | '?' | '»' | '”' | '’' | '%'
    )
}

static DIMENSIONS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([0-9.]+)mm").unwrap());
static MARGIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9.]+").unwrap());
static FURNITURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([^}]+)\}|[^{]+|\{").unwrap());
static LANG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z]{2,3}(?:-[A-Za-z0-9]{1,8})*$").unwrap());

fn css_content(text: &str, meta: &Mapping) -> String {
    let quote = |s: &str| {
        format!(
            "\"{}\"",
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', " ")
        )
    };
    FURNITURE
        .captures_iter(text)
        .map(|c| match c.get(1).map(|m| m.as_str()) {
            Some("chapter") => "string(chapter)".into(),
            Some("section") => "string(section)".into(),
            Some("page") => "counter(page)".into(),
            Some("total") => "counter(pages)".into(),
            Some(key) => quote(&meta.get(key).map(scalar).unwrap_or_else(|| key.into())),
            None => quote(&c[0]),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) enum Preview<'a> {
    Chapter(&'a [usize], crate::Counters),
    Slide(usize),
}

pub(crate) fn document(
    publication: &Publication,
    theme_css: &str,
    print: bool,
    preview: Option<Preview<'_>>,
    marker: Option<&str>,
) -> Result<String> {
    let theme = &publication.theme;
    let meta = &publication.metadata;
    let page = theme.metadata.get("page");
    let masters = theme.metadata.get("masters").and_then(Value::as_mapping);
    let lang = meta
        .get("lang")
        .or_else(|| theme.metadata.get("lang"))
        .and_then(Value::as_str)
        .unwrap_or("en");
    if !LANG.is_match(lang) {
        return Err(format!("invalid language tag {lang:?}").into());
    }
    let size = page
        .and_then(|m| m.get("size"))
        .map(scalar)
        .unwrap_or_else(|| "A4".into());
    let (width, height) = match size.trim().to_ascii_lowercase().as_str() {
        "a5" => (148.0, 210.0),
        "letter" => (215.9, 279.4),
        "16:9" => (254.0, 142.875),
        "4:3" => (254.0, 190.5),
        size => {
            let pair: Vec<f64> = DIMENSIONS
                .captures_iter(size)
                .filter_map(|m| m[1].parse().ok())
                .collect();
            match pair.as_slice() {
                [w, h] => (*w, *h),
                _ => (210.0, 297.0),
            }
        }
    };
    let margin = page
        .and_then(|m| m.get("margin"))
        .map(scalar)
        .and_then(|s| MARGIN.find(&s)?.as_str().parse::<f64>().ok())
        .unwrap_or(14.0);
    let deck = theme.metadata.get("mode").and_then(Value::as_str) == Some("deck");
    let page_margin = if deck { 0.0 } else { margin };
    let mut css = format!(":root{{--page-margin:{margin}mm}}\n{theme_css}");
    css.push_str(&format!(
        "@page{{size:{width}mm {height}mm;margin:{page_margin}mm}}html,body{{margin:0;padding:0}}"
    ));
    css.push_str(&format!(".page{{break-before:page;break-after:page;width:{width}mm;height:{height}mm;box-sizing:border-box;position:relative;overflow:hidden}}
        .slide{{width:{width}mm;height:{height}mm;box-sizing:border-box;overflow:hidden;page-break-after:always}}"));
    css.push_str(".page:first-child{break-before:auto}.slide:last-child{page-break-after:auto}
        h1{string-set:chapter content()}h2{string-set:section content()}h1,h2,h3,h4,h5,h6{break-after:avoid}
        .pagebreak{break-before:page;display:block;height:0;margin:0;padding:0}
        .unit{display:flow-root}.unit.keep{break-inside:avoid}
        figure{break-inside:avoid;margin:4mm 0}figcaption{font-size:8.5pt;color:var(--muted);margin-top:2mm}
        .unit img,figure img{width:100%;height:auto;display:block}
        .syntax-comment{color:#64748b}.syntax-keyword,.syntax-storage{color:#7c3aed}
        .syntax-string{color:#15803d}.syntax-constant{color:#a16207}.syntax-function{color:#1d4ed8}");
    let heading_family = "var(--heading-font),sans-serif";
    let body_family = "var(--body-font),serif";
    let font = format!("font-family:{heading_family};font-size:7.5pt;color:var(--muted)");
    let mut running_text = std::collections::BTreeSet::new();
    let mut register = |content: &str, family| {
        if !print {
            return;
        }
        for (string, level) in [("string(chapter", 1), ("string(section", 2)] {
            if content.contains(string) {
                running_text.insert((family, level));
            }
        }
    };
    if !deck && let Some(masters) = masters {
        for (key, value) in masters {
            let name = scalar(key);
            if name != "body" {
                css.push_str(&format!("@page master-{name}{{margin:0}}"));
                continue;
            }
            if value.get("furniture").and_then(Value::as_str) == Some("stamp") {
                register("string(chapter,first)", heading_family);
                css.push_str(&format!("@page{{@bottom-left{{content:string(chapter,first);{font};vertical-align:top;padding-top:3mm}}
                    @bottom-right{{content:counter(page);{font};vertical-align:top;padding-top:3mm}}}}"));
            }
            if let Some(header) = value.get("header") {
                for (key, side) in [("verso", "left"), ("recto", "right")] {
                    if let Some(text) = header.get(key).and_then(Value::as_str) {
                        let value = css_content(text, meta);
                        register(&value, heading_family);
                        css.push_str(&format!("@page:{side}{{@top-{side}{{content:{value};{font};vertical-align:bottom;padding-bottom:3mm}}}}"));
                    }
                }
            }
        }
    }
    for (edge, side, opposite, align) in [
        ("header", "top", "bottom", "bottom"),
        ("footer", "bottom", "top", "top"),
    ] {
        let config = meta.get(edge).or_else(|| theme.metadata.get(edge));
        if let Some(config) = config.filter(|c| !c.is_null() && c.as_bool() != Some(false)) {
            let config = config
                .as_mapping()
                .ok_or_else(|| format!("{edge}: expected a mapping or false"))?;
            for slot in ["left", "center", "right"] {
                if let Some(text) = config.get(slot).and_then(Value::as_str) {
                    let content = css_content(text, meta);
                    register(&content, body_family);
                    css.push_str(&format!("@page{{@{side}-{slot}{{content:{content};font-family:{body_family};font-size:9pt;color:var(--muted);vertical-align:{align};padding-{opposite}:4mm}}}}"));
                }
            }
        }
    }
    if deck {
        // Clip the fixed body while allowing the renderer to paint the positioned counter.
        css.push_str(
            ".slide.content,.slide.section{overflow:visible}
             .slide.content>.slide-body,.slide.section>.slide-body{overflow:hidden}
             .slide .toc-pg[data-slide]{font-family:var(--mono);font-size:12pt;font-weight:700;color:var(--accent)}
             .slide .toc-pg[data-slide]::after{content:none}",
        );
    }
    let title = meta.get("title").map(scalar).unwrap_or_default();
    let mut out = format!(
        "<!DOCTYPE html><html lang=\"{lang}\"><head><meta charset=\"utf-8\"><title>{}</title><style>{css}</style></head><body class=\"document\">",
        escape(&title)
    );
    if deck {
        let selected = match preview {
            Some(Preview::Slide(index)) => Some(index),
            _ => None,
        };
        emit_slides(publication, &mut out, selected, marker);
        out.push_str("</body></html>");
        return Ok(out);
    }
    let chapter = match preview {
        Some(Preview::Chapter(blocks, counters)) => Some((blocks, counters)),
        _ => None,
    };
    if let Some((_, counters)) = chapter {
        out.push_str(&format!(
            "<section style=\"counter-reset: chapter {} section {} part {} figure {} audio {}\">",
            counters.chapter, counters.section, counters.part, counters.figure, counters.audio
        ));
    }
    for (index, block) in publication.blocks.iter().enumerate() {
        if chapter.is_some_and(|(blocks, _)| blocks.binary_search(&index).is_err()) {
            continue;
        }
        let origin = preview_origin(marker, index) + &block.source_attribute();
        if block.page_break {
            out.push_str("<div class=\"pagebreak\"></div>");
        } else if let Some(title) = &block.contents {
            if !publication.screen {
                emit_contents(publication, title, None, &mut out);
            }
        } else if let Some(master) = &block.master {
            let classes = masters
                .and_then(|m| m.get(master))
                .and_then(|m| m.get("classes"))
                .and_then(Value::as_str)
                .unwrap_or("");
            out.push_str(&format!(
                "<div class=\"page {}\" style=\"page:master-{}\"{origin}>{}</div>",
                escape(classes),
                escape(master),
                block.html
            ));
        } else if !block.html.trim().is_empty() {
            let class = if block.keep { "unit keep" } else { "unit" };
            out.push_str(&format!(
                "<div class=\"{class}\"{origin}>{}</div>",
                block.html
            ));
        }
    }
    if chapter.is_some() {
        out.push_str("</section>");
    }
    // Umbruch resolves margin faces before running strings are known. Register
    // their glyphs in the same font and language context without painting text
    // or reserving any space in the document.
    for (family, level) in running_text {
        let labels = publication.blocks.iter().filter_map(|block| {
            let heading = block.heading.as_ref()?;
            (heading.level == level).then_some(heading.label.as_str())
        });
        let text = labels.collect::<Vec<_>>().join(" ");
        if !text.is_empty() {
            out.push_str(&format!(
                "<span lang=\"\" aria-hidden=\"true\" style=\"position:absolute;opacity:0;font-size:0;font-family:{family}\">{}</span>",
                escape(&text)
            ));
        }
    }
    out.push_str("</body></html>");
    Ok(out)
}

fn emit_contents(
    publication: &Publication,
    title: &str,
    slide_targets: Option<&BTreeMap<&str, usize>>,
    out: &mut String,
) {
    out.push_str(&format!(
        "<div class=\"unit\"><div class=\"toc-h\">{}</div></div>",
        escape(title)
    ));
    let depth = publication
        .metadata
        .get("toc_depth")
        .and_then(Value::as_u64)
        .unwrap_or(2);
    for heading in publication
        .blocks
        .iter()
        .filter_map(|block| block.heading.as_ref())
    {
        let Heading {
            level,
            id,
            label,
            classes,
            ..
        } = heading;
        if u64::from(*level) > depth || classes.iter().any(|class| class == "unlisted") {
            continue;
        }
        let page = slide_targets.and_then(|targets| targets.get(id.as_str()));
        let (attr, number) = page.map_or(("", String::new()), |page| {
            (" data-slide", page.to_string())
        });
        let id = escape(id);
        out.push_str(&format!("<div class=\"unit\"><a class=\"toc-entry toc-l{level}\" href=\"#{id}\"><span class=\"toc-txt\">{}</span><span class=\"toc-lead\"></span><span class=\"toc-pg\" data-ref=\"#{id}\"{attr}>{number}</span></a></div>", escape(label)));
    }
}

pub(crate) fn slides(publication: &Publication) -> Vec<(&str, Vec<&Block>)> {
    let mut slides = Vec::<(&str, Vec<&Block>)>::new();
    if publication
        .metadata
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        slides.push(("title", Vec::new()));
    }
    let mut pending = Vec::new();
    fn flush<'a>(slides: &mut Vec<(&'a str, Vec<&'a Block>)>, pending: &mut Vec<&'a Block>) {
        if !pending.is_empty() {
            slides.push(("content", std::mem::take(pending)));
        }
    }
    for block in publication
        .blocks
        .iter()
        .filter(|b| b.page_break || !b.html.trim().is_empty() || b.contents.is_some())
    {
        let heading = block.heading.as_ref().map(|h| h.level);
        if block.page_break || block.master.is_some() || matches!(heading, Some(1 | 2)) {
            flush(&mut slides, &mut pending);
        }
        if let Some(master) = block.master.as_deref() {
            slides.push((master, vec![block]));
        } else if heading == Some(1) {
            slides.push(("section", vec![block]));
        } else if !block.page_break {
            pending.push(block);
        }
    }
    flush(&mut slides, &mut pending);
    slides
}

impl Block {
    /// Mapped HTML reserves the marker for the enclosing block.
    pub fn assign_output_id(&mut self, id: usize) -> Result<()> {
        if crate::html::start_tags(&self.html)
            .any(|tag| crate::html::attr(&tag, b"data-source-id").is_some())
        {
            return Err(
                "Mapped HTML reserves the data-source-id attribute for block identifiers.".into(),
            );
        }
        self.output_id = Some(id);
        Ok(())
    }

    pub(crate) fn source_attribute(&self) -> String {
        self.output_id
            .map_or_else(String::new, |id| format!(" data-source-id=\"{id}\""))
    }
}

fn preview_origin(marker: Option<&str>, index: usize) -> String {
    marker.map_or_else(String::new, |marker| {
        format!(" data-preview-source=\"{}-{index}\"", escape(marker))
    })
}

fn emit_slides(
    publication: &Publication,
    out: &mut String,
    selected: Option<usize>,
    marker: Option<&str>,
) {
    let slides = slides(publication);
    let slide_targets = slides
        .iter()
        .enumerate()
        .flat_map(|(i, (_, blocks))| {
            blocks.iter().filter_map(move |block| {
                block
                    .heading
                    .as_ref()
                    .map(|heading| (heading.id.as_str(), i + 1))
            })
        })
        .collect();
    let total = slides.len();
    for (i, (kind, blocks)) in slides.into_iter().enumerate() {
        if selected.is_some_and(|selected| selected != i) {
            continue;
        }
        out.push_str(&format!("<div class=\"slide {}\">", escape(kind)));
        if kind == "title" && blocks.is_empty() {
            if let Some(layout) = publication.theme.masters.get("title") {
                out.push_str(&template(layout, &publication.metadata));
            }
        } else if let [block] = blocks.as_slice()
            && block.master.is_some()
        {
            if let Some(marker) = marker {
                let index = publication
                    .blocks
                    .iter()
                    .position(|candidate| std::ptr::eq(candidate, *block))
                    .unwrap();
                out.push_str(&format!(
                    "<div{}>{}</div>",
                    preview_origin(Some(marker), index),
                    block.html
                ));
            } else {
                if block.output_id.is_some() {
                    out.push_str(&format!(
                        "<div{}>{}</div>",
                        block.source_attribute(),
                        block.html
                    ));
                } else {
                    out.push_str(&block.html);
                }
            }
        } else {
            out.push_str(&format!(
                "<div class=\"slide-body\" data-fixed-frame=\"{}\">",
                i + 1
            ));
            for block in blocks {
                if let Some(title) = &block.contents {
                    emit_contents(publication, title, Some(&slide_targets), out);
                } else {
                    let origin = if let Some(marker) = marker {
                        let index = publication
                            .blocks
                            .iter()
                            .position(|candidate| std::ptr::eq(candidate, block))
                            .unwrap();
                        preview_origin(Some(marker), index)
                    } else {
                        block.source_attribute()
                    };
                    out.push_str(&format!("<div class=\"unit\"{origin}>{}</div>", block.html));
                }
            }
            out.push_str(&format!(
                "</div><div class=\"slide-counter\">{} / {total}</div>",
                i + 1
            ));
        }
        out.push_str("</div>");
    }
}
