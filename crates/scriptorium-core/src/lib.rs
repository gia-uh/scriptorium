//! Native, renderer-independent compilation of Scriptorium sources.
mod math;
mod media;
mod prepare;
mod publication;
mod render;
mod scan;
mod source;
mod theme;
mod timeline;

pub use publication::{Counters, Target, Unit};
pub use scan::Code;
pub use source::{Input, Origin, Source};
pub use theme::{Theme, template};

use regex::Regex;
use serde_yaml::{Mapping, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::LazyLock,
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
        render::document(self)
    }
}

/// Compile a loaded document without executing code or invoking a PDF engine.
pub fn compile(input: Input, options: &Options) -> Result<Publication> {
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
    let parser = pulldown_cmark::Parser::new(&prepared.text);
    let mut context = render::Compiler::new(
        &input,
        &prepared,
        parser.reference_definitions(),
        &theme,
        &metadata,
        &mut warnings,
    );
    let mut blocks = context.blocks(&prepared.text, 0, 0, false)?;
    let code = context.code;
    media::link_audio(
        &mut blocks,
        metadata
            .get("base-url")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let (assets, anchors, references) = index(&input, &blocks)?;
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

static HTML_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<!--.*?-->|<([a-z][\w:-]*)\b(?:[^>"']|"[^"]*"|'[^']*')*>"#).unwrap()
});
static HTML_ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\s(id|src|href|poster|data)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
        .unwrap()
});

type Index = (Vec<Asset>, BTreeMap<String, usize>, Vec<(usize, String)>);

fn index(input: &Input, blocks: &[Block]) -> Result<Index> {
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
        for tag in HTML_TAG.captures_iter(&block.html) {
            let Some(name) = tag.get(1) else {
                continue;
            };
            let name = name.as_str().to_ascii_lowercase();
            for c in HTML_ATTR.captures_iter(tag.get(0).unwrap().as_str()) {
                let value = c
                    .iter()
                    .skip(2)
                    .flatten()
                    .next()
                    .unwrap()
                    .as_str()
                    .replace("&amp;", "&")
                    .replace("&quot;", "\"")
                    .replace("&#x27;", "'");
                match c[1].to_ascii_lowercase().as_str() {
                    "id" => {
                        anchors.entry(value).or_insert(i);
                    }
                    "href" if value.starts_with('#') => references.push((i, value[1..].into())),
                    "src"
                        if matches!(
                            name.as_str(),
                            "img" | "audio" | "video" | "source" | "script"
                        ) =>
                    {
                        asset(&value, block.origin.clone())?
                    }
                    "poster" if name == "video" => asset(&value, block.origin.clone())?,
                    "data" if name == "object" => asset(&value, block.origin.clone())?,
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
