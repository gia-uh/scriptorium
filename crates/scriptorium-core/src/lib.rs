//! Native, renderer-independent compilation of Scriptorium sources.
mod execute;
mod html;
mod math;
mod math_syntax;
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

pub use execute::{Execution, InterpreterInput, RecordedExecution};
pub use publication::{Counters, Target, Unit};
pub use scan::Code;
pub use source::{Input, Origin, Source, SourceIoError};
pub use theme::{Theme, template};

use serde_yaml::{Mapping, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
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
    /// Half-open range in the original file identified by origin. Generated
    /// blocks can retain a diagnostic origin without an editable range.
    pub source_range: Option<std::ops::Range<usize>>,
    pub output_id: Option<usize>,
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
    pub freeze: Vec<serde_json::Value>,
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
        render::document(self, &self.theme.css, false, None, None)
    }

    /// Build print HTML with theme URLs usable from the publication asset base.
    pub fn print_html(&self) -> Result<String> {
        self.print_document(None, &self.input.asset_base)
    }

    /// Build print HTML with theme URLs rooted at a captured asset volume.
    pub fn print_html_under(&self, root: &Path) -> Result<String> {
        self.print_document(None, root)
    }

    /// Build provisional print HTML rooted at a captured asset volume.
    pub fn preview_print_under(&self, unit: usize, root: &Path) -> Result<String> {
        self.preview_document(unit, true, None, root)
    }

    /// Resolve screen references over the full publication before selecting a
    /// Web preview. Keep the single-document preprocessing and geometry.
    pub fn resolve_preview_references(&mut self) {
        publication::resolve_screen_refs(self);
    }

    /// Build a Web preview with private compiler provenance on its wrappers.
    pub fn preview_with_origins(&self, unit: usize, marker: &str) -> Result<String> {
        self.preview_document(unit, false, Some(marker), &self.input.asset_base)
    }

    fn preview_document(
        &self,
        unit: usize,
        print: bool,
        marker: Option<&str>,
        root: &Path,
    ) -> Result<String> {
        let units;
        let selection = if self.is_deck() {
            if unit >= render::slides(self).len() {
                return Err("unknown slide".into());
            }
            render::Preview::Slide(unit)
        } else {
            units = self.units();
            let blocks = &units.get(unit).ok_or("unknown chapter")?.blocks;
            let first = blocks[0];
            let mut counters = Counters::default();
            let mut chapter_position = 0;
            for target in self.targets.values().filter(|target| target.block < first) {
                counters.chapter = counters.chapter.max(target.counters.chapter);
                counters.part = counters.part.max(target.counters.part);
                counters.figure = counters.figure.max(target.counters.figure);
                counters.audio = counters.audio.max(target.counters.audio);
                if target.block >= chapter_position {
                    counters.section = target.counters.section;
                    chapter_position = target.block;
                }
            }
            render::Preview::Chapter(blocks, counters)
        };
        if print {
            self.print_document(Some(selection), root)
        } else {
            render::document(self, &self.theme.css, false, Some(selection), marker)
        }
    }

    pub fn is_deck(&self) -> bool {
        self.theme.metadata.get("mode").and_then(Value::as_str) == Some("deck")
    }

    pub fn preview_titles(&self) -> Vec<String> {
        if self.is_deck() {
            return render::slides(self)
                .iter()
                .enumerate()
                .map(|(index, (_, blocks))| {
                    blocks
                        .iter()
                        .find_map(|block| block.heading.as_ref())
                        .map_or_else(
                            || format!("Slide {}", index + 1),
                            |heading| heading.label.clone(),
                        )
                })
                .collect();
        }
        self.units()
            .iter()
            .map(|unit| {
                unit.blocks
                    .iter()
                    .find_map(|&index| {
                        let heading = self.blocks[index].heading.as_ref()?;
                        (Some(&heading.id) == unit.id.as_ref()).then(|| heading.label.clone())
                    })
                    .unwrap_or_else(|| "Front matter".to_owned())
            })
            .collect()
    }

    fn print_document(&self, preview: Option<render::Preview<'_>>, root: &Path) -> Result<String> {
        let mut css = theme::print_css(&self.theme, root)?;
        css.push_str("\n:where([data-outline-label]){bookmark-label:attr(data-outline-label)}
            :where(p){overflow-wrap:anywhere}
            pre.hl,pre.hl code,.hl pre,.hl pre code,pre.output,.checkpoint pre{white-space:pre-wrap;overflow-wrap:anywhere;word-break:normal;hyphens:none}
            .checkpoint pre{font-family:var(--mono-font),monospace;font-size:7.5pt;line-height:1.45}");
        let mut document = render::document(self, &css, true, preview, None)?;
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
    compile_edition_with_assets(input, options, mode, markers, AssetPolicy::Required)
}

/// Compile a project PDF edition, retaining the alt text of absent local images.
pub fn compile_project_print(
    input: Input,
    options: &Options,
    mode: Option<Execution>,
    markers: &BTreeMap<(usize, usize), String>,
) -> Result<Publication> {
    compile_edition_with_assets(input, options, mode, markers, AssetPolicy::ProjectPrint)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AssetPolicy {
    Required,
    ProjectPrint,
    Discover,
}

fn compile_edition_with_assets(
    input: Input,
    options: &Options,
    mode: Option<Execution>,
    markers: &BTreeMap<(usize, usize), String>,
    policy: AssetPolicy,
) -> Result<Publication> {
    let evaluation = match mode {
        Some(mode) => {
            execute::Evaluation::Execute(Box::new(execute::Session::new(&input, mode)?), None)
        }
        None => execute::Evaluation::Disabled,
    };
    compile_with_evaluation(input, options, evaluation, markers, policy)
}

/// Compile from a revision's working tree and record the cell outputs.
/// Generated resources remain in that tree, which the caller must seal
/// before publishing or reusing the recording.
pub fn compile_recording_execution(
    input: Input,
    options: &Options,
    mode: Execution,
    markers: &BTreeMap<(usize, usize), String>,
) -> Result<(Publication, RecordedExecution)> {
    compile_recording_in_snapshot(input, options, mode, None, None, markers)
}

/// Record an edition from a captured working tree while preserving legacy
/// frozen keys that were derived from the author's original import paths.
pub fn compile_recording_in_snapshot(
    input: Input,
    options: &Options,
    mode: Execution,
    original_base: Option<&Path>,
    cancelled: Option<Arc<AtomicBool>>,
    markers: &BTreeMap<(usize, usize), String>,
) -> Result<(Publication, RecordedExecution)> {
    let mut recording = RecordedExecution::default();
    let session = Box::new(execute::Session::with_legacy_base(
        &input,
        mode,
        original_base,
        cancelled,
    )?);
    let publication = compile_with_evaluation(
        input,
        options,
        execute::Evaluation::Execute(session, Some(&mut recording)),
        markers,
        AssetPolicy::Required,
    )?;
    Ok((publication, recording))
}

/// Compile another edition from the same revision, without executing cells,
/// reading the legacy freeze cache, or regenerating the recorded resources.
pub fn compile_replaying_execution(
    input: Input,
    options: &Options,
    recording: &RecordedExecution,
    markers: &BTreeMap<(usize, usize), String>,
) -> Result<Publication> {
    compile_with_evaluation(
        input,
        options,
        execute::Evaluation::Replay(recording, 0),
        markers,
        AssetPolicy::Required,
    )
}

/// Discover authored asset references before materials are copied into a
/// development revision. This pass never evaluates document code.
pub fn discover_preview_assets(input: Input, options: &Options) -> Result<Vec<Asset>> {
    let publication = compile_with_evaluation(
        input,
        options,
        execute::Evaluation::Disabled,
        &BTreeMap::new(),
        AssetPolicy::Discover,
    )?;
    Ok(publication.assets)
}

fn compile_with_evaluation(
    input: Input,
    options: &Options,
    execution: execute::Evaluation<'_>,
    markers: &BTreeMap<(usize, usize), String>,
    policy: AssetPolicy,
) -> Result<Publication> {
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
    let freeze = context.finish_execution()?;
    let code = context.code;
    media::link_audio(
        &mut blocks,
        metadata
            .get("base-url")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let (assets, anchors, references) =
        index(&input, &mut blocks, &asset_origins, policy, &mut warnings)?;
    if options.screen {
        blocks
            .iter_mut()
            .filter(|block| block.contents.is_some())
            .for_each(|block| block.html.clear());
    }
    let targets = publication::build_targets(&blocks);
    let mut publication = Publication {
        freeze,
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

fn index(
    input: &Input,
    blocks: &mut [Block],
    origins: &[render::AssetOrigins],
    policy: AssetPolicy,
    warnings: &mut Vec<String>,
) -> Result<Index> {
    let mut assets = Vec::new();
    let mut seen = BTreeSet::new();
    let mut anchors = BTreeMap::new();
    let mut references = Vec::new();
    let validate_assets = policy != AssetPolicy::Discover;
    let mut asset = |url: &str, origin: Option<Origin>, image: bool| -> Result<bool> {
        let discover_absolute = !validate_assets && url.starts_with('/') && !url.starts_with("//");
        if theme::external(url) && !url.starts_with("file:") && !discover_absolute {
            if !validate_assets && !url.starts_with('#') && !url.starts_with("data:") {
                // Dev reports the denied reference with its authored location
                // without resolving or fetching any bytes for it.
                assets.push(Asset {
                    url: url.into(),
                    path: PathBuf::new(),
                    origin,
                });
            }
            return Ok(false);
        }
        let path = theme::file_url(&input.asset_base, url)?
            .to_file_path()
            .map_err(|_| format!("invalid asset URL {url:?}"))?;
        if seen.insert(path.clone()) {
            if validate_assets && !path.is_file() {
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
                let diagnostic = format!(
                    "{location}missing asset {url:?} under {}",
                    input.asset_base.display()
                );
                if policy == AssetPolicy::ProjectPrint
                    && image
                    && !theme::external(url)
                    && absent_local_image(&path, &input.asset_base)
                {
                    seen.remove(&path);
                    warnings.push(diagnostic);
                    return Ok(true);
                }
                return Err(diagnostic.into());
            }
            assets.push(Asset {
                url: url.into(),
                path,
                origin,
            });
        }
        Ok(false)
    };
    for (i, block) in blocks.iter_mut().enumerate() {
        let mut fallbacks = Vec::new();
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
                        if asset(value, origin.cloned(), name == b"img" && key == b"src")? {
                            let mut fallback = String::from("<span");
                            for (name, value) in &tag.attributes {
                                if !matches!(name.as_slice(), b"src" | b"srcset" | b"alt") {
                                    fallback.push_str(&format!(
                                        " {}=\"{}\"",
                                        html::text(name),
                                        escape(html::text(value))
                                    ));
                                }
                            }
                            fallback.push('>');
                            fallback.push_str(&escape(html::attr(&tag, b"alt").unwrap_or("")));
                            fallback.push_str("</span>");
                            fallbacks.push((tag.span.start..tag.span.end, fallback));
                        }
                    }
                    _ => {}
                }
            }
        }
        for (span, fallback) in fallbacks.into_iter().rev() {
            block.html.replace_range(span, &fallback);
        }
    }
    if let Some(entries) = input.metadata.get("assets") {
        for entry in values(entries) {
            asset(
                entry.as_str().ok_or("assets must contain paths")?,
                None,
                false,
            )?;
        }
    }
    Ok((assets, anchors, references))
}

// Stop at the first existing component so an absent child cannot mask a
// symlink out of the project, a dangling symlink or an inaccessible path.
fn absent_local_image(path: &Path, base: &Path) -> bool {
    // Match the lexical form produced by file_url for the asset. On Windows,
    // converting a file URL to a path removes the canonical verbatim prefix.
    let Some(lexical_base) = theme::file_url(base, ".")
        .ok()
        .and_then(|url| url.to_file_path().ok())
    else {
        return false;
    };
    if !path.starts_with(lexical_base) {
        return false;
    }
    for component in path.ancestors() {
        match component.symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(_) if component != path => {
                return component
                    .canonicalize()
                    .is_ok_and(|parent| parent.starts_with(base) && parent.is_dir());
            }
            _ => return false,
        }
    }
    false
}
