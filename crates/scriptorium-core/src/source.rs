use crate::{Result, scalar};
use regex::Regex;
use serde_yaml::{Mapping, Value};
use std::{
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::LazyLock,
};

/// One occurrence in manifest order. Repeated paths retain separate ranges.
#[derive(Debug, Clone)]
pub struct Source {
    pub path: PathBuf,
    pub directory: PathBuf,
    pub occurrence: usize,
    pub assembled: Range<usize>,
    /// Original source line corresponding to each assembled line.
    pub lines: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub occurrence: usize,
    pub first_line: usize,
    pub last_line: usize,
}

#[derive(Debug, Clone)]
pub struct Input {
    pub path: PathBuf,
    pub asset_base: PathBuf,
    pub sources: Vec<Source>,
    pub markdown: String,
    pub metadata: Mapping,
    pub variables: Mapping,
    pub outputs: Mapping,
    pub code_root: Option<PathBuf>,
    pub theme: String,
}

/// An I/O failure while locating or reading an input document.
#[derive(Debug)]
pub struct SourceIoError {
    path: PathBuf,
    error: std::io::Error,
}

impl std::fmt::Display for SourceIoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.error)
    }
}

impl std::error::Error for SourceIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

fn source_error(path: &Path, error: std::io::Error) -> SourceIoError {
    SourceIoError {
        path: path.to_owned(),
        error,
    }
}

pub(crate) fn read(path: &Path) -> Result<String> {
    Ok(fs::read_to_string(path)
        .map_err(|e| source_error(path, e))?
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

fn resolve(path: &Path) -> Result<PathBuf> {
    Ok(path.canonicalize().map_err(|e| source_error(path, e))?)
}

pub(crate) fn yaml(text: &str) -> Result<Mapping> {
    match serde_yaml::from_str(text)? {
        Value::Mapping(map) => Ok(map),
        Value::Null => Ok(Mapping::new()),
        _ => Err("expected a YAML mapping".into()),
    }
}

pub(crate) fn frontmatter(text: &str) -> (&str, &str, usize) {
    if let Some(after) = text.strip_prefix("---\n") {
        let mut offset = 4;
        for line in after.split_inclusive('\n') {
            if line.trim_end() == "---" {
                return (
                    &text[4..offset],
                    &text[offset + line.len()..],
                    text[..offset + line.len()]
                        .bytes()
                        .filter(|&b| b == b'\n')
                        .count()
                        + 1,
                );
            }
            offset += line.len();
        }
    }
    ("", text, 1)
}

pub(crate) static HOLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{\s*([\w.-]+)\s*\}\}").unwrap());

fn append(markdown: &mut String, text: &str, first_line: usize, vars: &Mapping) -> Vec<usize> {
    let mut lines = vec![first_line];
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let replaced = HOLE.replace_all(line, |c: &regex::Captures| {
            vars.get(&c[1])
                .map(scalar)
                .unwrap_or_else(|| c[0].to_owned())
        });
        lines.extend(
            replaced
                .bytes()
                .filter(|&b| b == b'\n')
                .map(|_| first_line + i),
        );
        if line.ends_with('\n') {
            *lines.last_mut().unwrap() += 1;
        }
        markdown.push_str(&replaced);
    }
    lines
}

impl Input {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let declared = std::path::absolute(path.as_ref())?;
        let path = resolve(&declared)?;
        let asset_base = path.parent().ok_or("input has no parent")?.to_owned();
        let text = read(&path)?;
        let mut input = Self {
            path: declared.clone(),
            asset_base,
            sources: Vec::new(),
            markdown: String::new(),
            metadata: Mapping::new(),
            variables: Mapping::new(),
            outputs: Mapping::new(),
            code_root: None,
            theme: "report".into(),
        };
        if matches!(
            declared.extension().and_then(|v| v.to_str()),
            Some("yaml" | "yml")
        ) {
            let spec = yaml(&text)?;
            input.theme = spec
                .get("theme")
                .map(scalar)
                .unwrap_or_else(|| "book".into());
            input.variables = mapping(&spec, "vars")?;
            input.outputs = mapping(&spec, "outputs")?;
            if !spec.contains_key("outputs") || spec["outputs"].is_null() {
                input.outputs = yaml("pdf: {format: pdf, file: book.pdf}")?;
            }
            validate_outputs(&mut input.outputs)?;
            input.code_root = spec
                .get("code")
                .and_then(|v| v.get("root"))
                .and_then(Value::as_str)
                .map(PathBuf::from);
            for key in [
                "bibliography",
                "nocite",
                "glossary",
                "css",
                "footnotes",
                "header",
                "footer",
                "lang",
                "base-url",
                "html-refs",
                "timeline",
                "timeline-group",
                "timeline-group-max",
                "execute",
                "assets",
            ] {
                if let Some(value) = spec.get(key) {
                    input.metadata.insert(key.into(), value.clone());
                }
            }
            if let Some(files) = spec.get("files") {
                for file in files.as_sequence().ok_or("files must be a sequence")? {
                    let declared = input
                        .asset_base
                        .join(file.as_str().ok_or("file must be a path")?);
                    let source = resolve(&declared)?;
                    let content = read(&source)?;
                    let (_, body, first) = frontmatter(&content);
                    let leading = body.len() - body.trim_start().len();
                    let line = first + body[..leading].bytes().filter(|&b| b == b'\n').count();
                    if !input.sources.is_empty() {
                        input.markdown.push_str("\n\n\\newpage\n\n");
                    }
                    input.push(declared, source, body.trim(), line);
                }
            }
        } else {
            let (front, body, line) = frontmatter(&text);
            input.metadata = yaml(front)?;
            if let Some(theme) = input.metadata.get("theme") {
                input.theme = scalar(theme);
            }
            input.push(declared, path, body, line);
        }
        Ok(input)
    }

    fn push(&mut self, path: PathBuf, resolved: PathBuf, body: &str, line: usize) {
        let start = self.markdown.len();
        let lines = append(&mut self.markdown, body, line, &self.variables);
        self.sources.push(Source {
            directory: resolved.parent().unwrap().to_owned(),
            path,
            occurrence: self.sources.len(),
            assembled: start..self.markdown.len(),
            lines,
        });
    }

    pub(crate) fn origin(&self, range: Range<usize>) -> Option<Origin> {
        let source = self
            .sources
            .iter()
            .find(|s| s.assembled.contains(&range.start))?;
        let start = source.assembled.start;
        let end = range.end.saturating_sub(1).min(source.assembled.end);
        let line = |at| {
            self.markdown[start..at]
                .bytes()
                .filter(|&b| b == b'\n')
                .count()
        };
        let end = self.markdown.floor_char_boundary(end);
        Some(Origin {
            occurrence: source.occurrence,
            first_line: source.lines[line(range.start)],
            last_line: source.lines[line(end)],
        })
    }
}

pub(crate) fn mapping(map: &Mapping, key: &str) -> Result<Mapping> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(Mapping::new()),
        Some(Value::Mapping(value)) => Ok(value.clone()),
        _ => Err(format!("{key}: expected a mapping").into()),
    }
}

fn validate_outputs(outputs: &mut Mapping) -> Result<()> {
    for (name, value) in outputs.iter_mut() {
        let name = name.as_str().ok_or("output name must be a string")?;
        let output = value.as_mapping_mut().ok_or("output must be a mapping")?;
        let format = output.get("format").and_then(Value::as_str).unwrap_or("");
        let keys = match format {
            "pdf" => "format file page vars",
            "tangle" => {
                if output.get("checkpoints").is_some_and(|v| !v.is_bool()) {
                    return Err(format!("outputs.{name}.checkpoints: expected a boolean").into());
                }
                if output.get("dir").is_some_and(|v| !v.is_string()) {
                    return Err(format!("outputs.{name}.dir: expected a path").into());
                }
                "format dir checkpoints"
            }
            "html" => {
                "format dir vars cover image-max-width image-quality offline-images offline-media js css"
            }
            "docs" => {
                "format dir vars image-max-width image-quality js css repo-url logo favicon version palette typography edit-path footer"
            }
            _ => return Err(format!("outputs.{name}: invalid format {format:?}").into()),
        };
        for key in output.keys() {
            if !keys.split_whitespace().any(|k| key.as_str() == Some(k)) {
                return Err(format!("outputs.{name}: unknown key {}", scalar(key)).into());
            }
        }
        if let Some(palette) = output.get("palette").filter(|value| !value.is_null()) {
            let palette = palette
                .as_mapping()
                .ok_or_else(|| format!("outputs.{name}.palette: expected a mapping"))?;
            if !palette
                .keys()
                .all(|key| matches!(key.as_str(), Some("primary" | "accent" | "scheme")))
            {
                return Err(
                    format!("outputs.{name}.palette: expected primary, accent or scheme").into(),
                );
            }
            if palette
                .get("scheme")
                .is_some_and(|value| !matches!(value.as_str(), Some("auto" | "light" | "dark")))
            {
                return Err(
                    format!("outputs.{name}.palette.scheme: expected auto, light or dark").into(),
                );
            }
        }
        if output
            .get("typography")
            .is_some_and(|value| !matches!(value.as_str(), Some("docs" | "theme")))
        {
            return Err(format!("outputs.{name}.typography: expected docs or theme").into());
        }
        if format == "pdf" {
            output
                .entry("file".into())
                .or_insert_with(|| format!("{name}.pdf").into());
        } else {
            output.entry("dir".into()).or_insert_with(|| name.into());
        }
    }
    Ok(())
}
