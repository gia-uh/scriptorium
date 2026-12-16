//! Native, renderer-independent compilation of Scriptorium sources.
mod execute;
mod html;
mod math;
mod media;
mod prepare;
mod publication;
mod render;
mod salt;
mod scan;
mod source;
pub mod tangle;
mod theme;
mod timeline;
pub mod web;

pub use execute::Execution;
pub use publication::{Counters, Target, Unit};
pub use scan::Code;
pub use source::{Input, Origin, Source, SourceIoError};
pub use theme::{Theme, template};

use serde_yaml::{Mapping, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(crate) fn scalar(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(v) => if *v { "True" } else { "False" }.into(),
        Value::Null => "None".into(),
        Value::Sequence(items) => items.iter().map(scalar).collect::<Vec<_>>().join(", "),
        _ => serde_yaml::to_string(value)
            .unwrap_or_default()
            .trim_end()
            .to_owned(),
    }
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

#[derive(Debug, Default)]
pub struct Options {
    pub theme: Option<String>,
    pub variables: Mapping,
    pub page: Mapping,
    pub screen: bool,
}

#[derive(Debug, Clone)]
pub struct Heading {
    pub level: u8,
    pub id: String,
    pub label: String,
    pub explicit: bool,
    pub classes: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Block {
    pub html: String,
    pub origin: Option<Origin>,
    pub heading: Option<Heading>,
    pub master: Option<String>,
    pub keep: bool,
    pub page_break: bool,
    pub contents: Option<String>,
    pub code: Option<usize>,
}

#[derive(Debug)]
pub struct Asset {
    pub url: String,
    pub path: PathBuf,
    pub origin: Option<Origin>,
}

#[derive(Debug)]
pub struct Publication {
    pub input: Input,
    pub blocks: Vec<Block>,
    pub code: Vec<Code>,
    pub metadata: Mapping,
    pub theme: Theme,
    pub assets: Vec<Asset>,
    pub anchors: BTreeMap<String, usize>,
    pub references: Vec<(usize, String)>,
    pub targets: BTreeMap<String, Target>,
    pub warnings: Vec<String>,
    pub screen: bool,
}

impl Publication {
    pub fn html(&self) -> Result<String> {
        render::document(self, &self.theme.css, false)
    }

    /// Build print HTML with theme URLs usable from the publication asset base.
    pub fn print_html(&self) -> Result<String> {
        let mut css = theme::print_css(&self.theme, &self.input.asset_base)?;
        css.push_str("\n:where([data-outline-label]){bookmark-label:attr(data-outline-label)}
            :where(p){overflow-wrap:anywhere}
            pre.hl,pre.hl code,.hl pre,.hl pre code,pre.output,.checkpoint pre{white-space:pre-wrap;overflow-wrap:anywhere;word-break:normal;hyphens:none}
            .checkpoint pre{font-family:var(--mono-font),monospace;font-size:7.5pt;line-height:1.45}");
        let mut document = render::document(self, &css, true)?;
        let headings: BTreeMap<_, _> = self
            .blocks
            .iter()
            .filter_map(|block| block.heading.as_ref())
            .map(|heading| (heading.id.as_str(), heading.label.as_str()))
            .collect();
        let edits: Vec<_> = html::start_tags(&document)
            .filter_map(|tag| {
                let name = html::text(&tag.name);
                let start = tag.span.start;
                if matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                    let label = headings.get(html::attr(&tag, b"id")?)?;
                    let position = start + 1 + name.len();
                    return Some((
                        position..position,
                        format!(" data-outline-label=\"{}\"", escape(label)),
                    ));
                }
                // A missing glyph in the generated arrow must not change the
                // font of the whole bibliography entry in the PDF.
                if name == "a"
                    && html::attr(&tag, b"class") == Some("cite-back")
                    && html::attr(&tag, b"href")?.starts_with("#citeref-")
                {
                    let preceding = document[..start].strip_suffix(" ↩ ")?;
                    return Some((preceding.len()..start, " <span>↩</span> ".into()));
                }
                None
            })
            .collect();
        for (range, replacement) in edits.into_iter().rev() {
            document.replace_range(range, &replacement);
        }
        Ok(document)
    }
}

/// Compile a loaded document without executing code or invoking a PDF engine.
pub fn compile(input: Input, options: &Options) -> Result<Publication> {
    compile_with_execution(input, options, None)
}

/// Compile a publication with optional live or frozen cell evaluation.
pub fn compile_with_execution(
    input: Input,
    options: &Options,
    mode: Option<Execution>,
) -> Result<Publication> {
    compile_edition(input, options, mode, &BTreeMap::new())
}

/// Compile an edition with preflighted checkpoint markup keyed by occurrence and source line.
pub fn compile_edition(
    input: Input,
    options: &Options,
    mode: Option<Execution>,
    markers: &BTreeMap<(usize, usize), String>,
) -> Result<Publication> {
    let execution = mode
        .map(|mode| execute::Session::new(&input, mode))
        .transpose()?;
    let mut theme = Theme::load(
        options.theme.as_deref().unwrap_or(&input.theme),
        &input.asset_base,
    )?;
    if !options.page.is_empty() {
        let mut page = source::mapping(&theme.metadata, "page")?;
        page.extend(options.page.clone());
        theme.metadata.insert("page".into(), page.into());
    }
    let mut vars = theme.variables.clone();
    vars.extend(input.variables.clone());
    vars.extend(options.variables.clone());
    let mut metadata = vars.clone();
    metadata.extend(input.metadata.clone());
    vars.extend(source::mapping(&metadata, "vars")?);
    let mut warnings = Vec::new();
    if let Some(css) = metadata.get("css") {
        for css in values(css) {
            let path = input
                .asset_base
                .join(css.as_str().ok_or("css must contain paths")?);
            match source::read(&path) {
                Ok(content) => {
                    theme.dependencies.push(path);
                    theme.css.push('\n');
                    theme.css.push_str(&content);
                }
                Err(error) => warnings.push(error.to_string()),
            }
        }
    }
    for key in [
        "accent",
        "accent-dark",
        "brand",
        "brand-dark",
        "ink",
        "muted",
        "rule",
        "body-font",
        "heading-font",
        "mono-font",
        "figure-label",
        "figure-ref-label",
        "audio-label",
        "audio-ref-label",
    ] {
        if let Some(value) = vars.get(key) {
            let mut value = scalar(value);
            if key.ends_with("-label") && !value.starts_with(['"', '\'']) {
                value = format!("\"{}\"", value.replace('"', "\\\""));
            } else if key.ends_with("-font")
                && value.contains(' ')
                && !value.starts_with(['"', '\''])
            {
                value = format!("'{value}'");
            }
            theme.css.push_str(&format!("\n:root{{--{key}:{value};}}"));
        }
    }
    let prepared = prepare::prepare(&input, &theme, &metadata, options.screen, &mut warnings)?;
    let markdown = html::markdown_input(&prepared.text, pulldown_cmark::Options::empty());
    let parser = pulldown_cmark::Parser::new(&markdown);
    let mut context = render::Compiler::new(
        &input,
        &prepared,
        parser.reference_definitions(),
        &theme,
        &metadata,
        &mut warnings,
        execution,
    );
    context.markers = markers;
    let (mut blocks, asset_origins): (Vec<_>, Vec<_>) = context
        .blocks(&prepared.text, 0, 0, false)?
        .into_iter()
        .map(|rendered| (rendered.block, rendered.asset_origins))
        .unzip();
    let code = context.code;
    media::link_audio(
        &mut blocks,
        metadata
            .get("base-url")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let (assets, anchors, references) = index(&input, &blocks, &asset_origins)?;
    if options.screen {
        blocks
            .iter_mut()
            .filter(|block| block.contents.is_some())
            .for_each(|block| block.html.clear());
    }
    let targets = publication::build_targets(&blocks);
    let mut publication = Publication {
        input,
        blocks,
        code,
        metadata,
        theme,
        assets,
        anchors,
        references,
        targets,
        warnings,
        screen: options.screen,
    };
    if options.screen {
        publication::resolve_screen_refs(&mut publication);
    }
    Ok(publication)
}

fn values(value: &Value) -> Vec<&Value> {
    match value {
        Value::Null => Vec::new(),
        Value::Sequence(items) => items.iter().collect(),
        _ => vec![value],
    }
}

type Index = (Vec<Asset>, BTreeMap<String, usize>, Vec<(usize, String)>);

fn index(input: &Input, blocks: &[Block], origins: &[render::AssetOrigins]) -> Result<Index> {
    let mut assets = Vec::new();
    let mut seen = BTreeSet::new();
    let mut anchors = BTreeMap::new();
    let mut references = Vec::new();
    let mut asset = |url: &str, origin: Option<Origin>| -> Result<()> {
        if theme::external(url) && !url.starts_with("file:") {
            return Ok(());
        }
        let path = theme::file_url(&input.asset_base, url)?
            .to_file_path()
            .map_err(|_| format!("invalid asset URL {url:?}"))?;
        if seen.insert(path.clone()) {
            if !path.is_file() {
                let location = origin
                    .as_ref()
                    .map(|origin| {
                        format!(
                            "{}:{}: ",
                            input.sources[origin.occurrence].path.display(),
                            origin.first_line
                        )
                    })
                    .unwrap_or_default();
                return Err(format!(
                    "{location}missing asset {url:?} under {}",
                    input.asset_base.display()
                )
                .into());
            }
            assets.push(Asset {
                url: url.into(),
                path,
                origin,
            });
        }
        Ok(())
    };
    for (i, block) in blocks.iter().enumerate() {
        for tag in html::start_tags(&block.html) {
            let name = tag.name.as_slice();
            let mut attributes: Vec<_> = tag.attributes.iter().collect();
            attributes.sort_unstable_by_key(|(_, value)| value.span.start);
            for (key, value) in attributes {
                let value = html::text(value);
                match key.as_slice() {
                    b"id" => {
                        anchors.entry(value.to_owned()).or_insert(i);
                    }
                    b"href" if value.starts_with('#') => references.push((i, value[1..].into())),
                    key if html::asset_attribute(name, key) => {
                        let origin = origins[i]
                            .get(&(name.to_vec(), key.to_vec(), value.to_owned()))
                            .or(block.origin.as_ref());
                        asset(value, origin.cloned())?;
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(entries) = input.metadata.get("assets") {
        for entry in values(entries) {
            asset(entry.as_str().ok_or("assets must contain paths")?, None)?;
        }
    }
    Ok((assets, anchors, references))
}
