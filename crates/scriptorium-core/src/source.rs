use crate::{Result, scalar};
use regex::Regex;
use serde_yaml::{Mapping, Value};
use sha2::{Digest, Sha256};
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
    pub sha256: Option<String>,
    offsets: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub occurrence: usize,
    pub first_line: usize,
    pub last_line: usize,
}

#[derive(Debug, Clone)]
pub struct Input {
    /// Caller-supplied evidence. Document metadata cannot authorize a replay.
    pub freeze_policy: Option<serde_json::Value>,
    pub path: PathBuf,
    pub sha256: Option<String>,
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

fn raw(path: &Path) -> Result<String> {
    Ok(fs::read_to_string(path).map_err(|e| source_error(path, e))?)
}

pub(crate) fn read(path: &Path) -> Result<String> {
    Ok(normalize(&raw(path)?))
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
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

// Each assembled byte boundary points into the original, unnormalized file.
// A boundary inside an expanded variable cannot anchor a selection.
fn boundaries(raw: &str, body_start: usize, body: &str, vars: &Mapping) -> Vec<usize> {
    let raw_offsets = raw
        .as_bytes()
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            (!(*b == b'\n' && i > 0 && raw.as_bytes()[i - 1] == b'\r')).then_some(i)
        })
        .chain([raw.len()])
        .skip(body_start)
        .take(body.len() + 1)
        .collect::<Vec<_>>();
    let mut replacements = Vec::new();
    let mut start = 0;
    for line in body.split_inclusive('\n') {
        for captures in HOLE.captures_iter(line) {
            if let Some(value) = vars.get(&captures[1]) {
                let span = captures.get(0).unwrap();
                replacements.push((
                    start + span.start()..start + span.end(),
                    scalar(value).len(),
                ));
            }
        }
        start += line.len();
    }
    if replacements.is_empty() {
        return raw_offsets;
    }
    let mut result = Vec::new();
    let mut cursor = 0;
    for (span, size) in replacements {
        result.extend_from_slice(&raw_offsets[cursor..span.start]);
        if size > 0 {
            result.push(raw_offsets[span.start]);
            result.extend(std::iter::repeat_n(usize::MAX, size - 1));
        }
        cursor = span.end;
    }
    result.extend_from_slice(&raw_offsets[cursor..]);
    result
}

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
        Self::load_inner(path.as_ref(), false)
    }

    /// Retain the identity and original UTF-8 byte boundaries of each input.
    pub fn load_mapped(path: impl AsRef<Path>) -> Result<Self> {
        Self::load_inner(path.as_ref(), true)
    }

    fn load_inner(path: &Path, mapped: bool) -> Result<Self> {
        let declared = std::path::absolute(path)?;
        let path = resolve(&declared)?;
        let asset_base = path.parent().ok_or("input has no parent")?.to_owned();
        let original = raw(&path)?;
        let text = normalize(&original);
        let mut input = Self {
            freeze_policy: None,
            path: declared.clone(),
            sha256: mapped.then(|| format!("{:x}", Sha256::digest(original.as_bytes()))),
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
                    let bytes = raw(&source)?;
                    let content = normalize(&bytes);
                    let (_, body, first) = frontmatter(&content);
                    let leading = body.len() - body.trim_start().len();
                    let line = first + body[..leading].bytes().filter(|&b| b == b'\n').count();
                    if !input.sources.is_empty() {
                        input.markdown.push_str("\n\n\\newpage\n\n");
                    }
                    input.push(
                        declared,
                        source,
                        body.trim(),
                        line,
                        &bytes,
                        content.len() - body.len() + leading,
                    );
                }
            }
        } else {
            let (front, body, line) = frontmatter(&text);
            input.metadata = yaml(front)?;
            if let Some(theme) = input.metadata.get("theme") {
                input.theme = scalar(theme);
            }
            input.push(
                declared,
                path,
                body,
                line,
                &original,
                text.len() - body.len(),
            );
        }
        Ok(input)
    }

    fn push(
        &mut self,
        path: PathBuf,
        resolved: PathBuf,
        body: &str,
        line: usize,
        raw: &str,
        body_start: usize,
    ) {
        let start = self.markdown.len();
        let lines = append(&mut self.markdown, body, line, &self.variables);
        self.sources.push(Source {
            directory: resolved.parent().unwrap().to_owned(),
            path,
            occurrence: self.sources.len(),
            assembled: start..self.markdown.len(),
            lines,
            sha256: self
                .sha256
                .as_ref()
                .map(|_| format!("{:x}", Sha256::digest(raw.as_bytes()))),
            offsets: if self.sha256.is_some() {
                boundaries(raw, body_start, body, &self.variables)
            } else {
                Vec::new()
            },
        });
    }

    pub(crate) fn raw_range(&self, range: Range<usize>) -> Option<Range<usize>> {
        self.sha256.as_ref()?;
        let source = self
            .sources
            .iter()
            .find(|s| s.assembled.contains(&range.start))?;
        let at = |i| source.offsets.get(i - source.assembled.start).copied();
        let start = at(range.start)?;
        let end = at(range.end)?;
        (start < end && end != usize::MAX).then_some(start..end)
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
