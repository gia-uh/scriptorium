use crate::{Input, Origin, Result, Theme, escape, scalar, source};
use pulldown_cmark::{Event, Options, Parser, Tag};
use regex::Regex;
use serde_yaml::{Mapping, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::LazyLock,
};

pub(crate) struct Prepared {
    pub text: String,
    offsets: Vec<usize>,
}

#[derive(Default)]
struct Replacement {
    text: String,
    copied: Vec<(usize, Vec<usize>)>,
}

impl Replacement {
    fn push(&mut self, text: &str) {
        self.text.push_str(text);
    }

    fn copy(&mut self, source: &Prepared, range: Range<usize>) {
        self.copied
            .push((self.text.len(), source.offsets[range.clone()].to_vec()));
        self.push(&source.text[range]);
    }

    fn append(&mut self, other: &Self) {
        self.copied.extend(
            other
                .copied
                .iter()
                .map(|(at, offsets)| (self.text.len() + at, offsets.clone())),
        );
        self.push(&other.text);
    }
}

impl From<String> for Replacement {
    fn from(text: String) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }
}

impl Prepared {
    fn new(text: &str) -> Self {
        Self {
            text: text.into(),
            offsets: (0..=text.len()).collect(),
        }
    }

    pub(crate) fn edit(&mut self, edits: Vec<(Range<usize>, String)>) {
        self.edit_mapped(
            edits
                .into_iter()
                .map(|(range, text)| (range, text.into()))
                .collect(),
        );
    }

    fn edit_mapped(&mut self, mut edits: Vec<(Range<usize>, Replacement)>) {
        edits.sort_by_key(|(range, _)| range.start);
        let mut text = String::new();
        let mut offsets = Vec::new();
        let mut cursor = 0;
        for (range, value) in edits {
            if range.start < cursor {
                continue;
            }
            text.push_str(&self.text[cursor..range.start]);
            offsets.extend_from_slice(&self.offsets[cursor..range.start]);
            let start = text.len();
            text.push_str(&value.text);
            offsets.resize(text.len(), self.offsets[range.start]);
            for (at, copied) in value.copied {
                offsets[start + at..start + at + copied.len()].copy_from_slice(&copied);
            }
            cursor = range.end;
        }
        text.push_str(&self.text[cursor..]);
        offsets.extend_from_slice(&self.offsets[cursor..]);
        self.text = text;
        self.offsets = offsets;
    }

    pub fn raw_range(&self, input: &Input, span: Range<usize>) -> Option<Range<usize>> {
        input.sha256.as_ref()?;
        let end = span.start + self.text[span.clone()].trim_end_matches('\n').len();
        // Inserted sections have no width in the assembled source. Using the
        // exclusive boundary also includes the entire final citation marker.
        let start = self.offsets[span.start];
        let stop = self.offsets[end];
        if start >= stop {
            return None;
        }
        input.raw_range(start..stop)
    }

    pub fn origin(&self, input: &Input, span: Range<usize>) -> Option<Origin> {
        let start = self.offsets[span.start];
        let last = self.offsets[span.end.saturating_sub(1)];
        input.origin(start..last.max(start) + 1)
    }

    pub(crate) fn spans(&self, pattern: &Regex) -> Vec<(Range<usize>, Vec<String>)> {
        let protected = protected(&self.text);
        pattern
            .captures_iter(&self.text)
            .filter_map(|c| {
                let span = c.get(0)?.range();
                let slashes = self.text.as_bytes()[..span.start]
                    .iter()
                    .rev()
                    .take_while(|&&b| b == b'\\')
                    .count();
                let i = protected.partition_point(|r| r.end <= span.start);
                if slashes % 2 != 0 || protected.get(i).is_some_and(|r| r.start <= span.start) {
                    return None;
                }
                Some((
                    span,
                    c.iter()
                        .skip(1)
                        .map(|m| m.map_or("", |v| v.as_str()).to_owned())
                        .collect(),
                ))
            })
            .collect()
    }
}

fn protected(text: &str) -> Vec<Range<usize>> {
    let options = Options::ENABLE_MATH;
    let base = crate::html::markdown_input(text, options);
    let input = crate::math_syntax::mask_math(&base, options);
    let mut spans: Vec<_> = Parser::new_ext(&input.text, options)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. })
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Code(_)
            | Event::Html(_)
            | Event::InlineHtml(_) => Some(range),
            _ => None,
        })
        .collect();
    spans.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for span in spans {
        if let Some(last) = merged.last_mut().filter(|last| last.end >= span.start) {
            last.end = last.end.max(span.end);
        } else {
            merged.push(span);
        }
    }
    merged
}

static NOTE_DEF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\[\^([\w-]+)\]:[ \t]*([^\n]*(?:\n(?:[ \t]+[^\n]+|\n[ \t]+[^\n]+))*)").unwrap()
});
static NOTE_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\^([\w-]+)\]").unwrap());
static CHAPTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^#[ \t]").unwrap());
static CITE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([+-]?)@[\w:./-]+(?:\s*[,;]\s*@[\w:./-]+)*\]").unwrap());
static CITE_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@([\w:./-]+)").unwrap());
static GLOSS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\[\]]*)\]\{~([\w.-]+)\}|\[~([\w.-]+)\]").unwrap());

fn note_suffix(index: usize, total: usize) -> String {
    if total < 2 {
        String::new()
    } else if index < 26 {
        ((b'a' + index as u8) as char).to_string()
    } else {
        format!("-{}", index + 1)
    }
}

fn footnotes(prepared: &mut Prepared, mode: &str, warnings: &mut Vec<String>) {
    let mut defs = BTreeMap::new();
    let definitions = prepared
        .spans(&NOTE_DEF)
        .into_iter()
        .map(|(range, c)| {
            let mut body = Replacement::default();
            let definition = NOTE_DEF.captures(&prepared.text[range.clone()]).unwrap();
            let content = definition.get(2).unwrap();
            let mut line_start = range.start + content.start();
            for line in content.as_str().split_inclusive('\n') {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    if !body.text.is_empty() {
                        body.push(" ");
                    }
                    let start = line_start + line.len() - line.trim_start().len();
                    body.copy(prepared, start..start + trimmed.len());
                }
                line_start += line.len();
            }
            defs.insert(c[0].clone(), body);
            (range, String::new())
        })
        .collect();
    prepared.edit(definitions);
    let mut chapters: Vec<_> = if mode == "chapter" {
        prepared
            .spans(&CHAPTER)
            .into_iter()
            .map(|(r, _)| r.start)
            .collect()
    } else {
        Vec::new()
    };
    if chapters
        .first()
        .is_none_or(|&at| !prepared.text[..at].trim().is_empty())
    {
        chapters.insert(0, 0);
    }
    let mut notes = vec![Vec::<(String, usize)>::new(); chapters.len()];
    let mut uses = Vec::new();
    let mut seen = BTreeSet::new();
    for (range, c) in prepared.spans(&NOTE_REF) {
        let key = &c[0];
        if !defs.contains_key(key) {
            warnings.push(format!("footnote [^{key}] has no definition"));
            continue;
        }
        seen.insert(key.clone());
        let chapter = chapters
            .partition_point(|&at| at <= range.start)
            .saturating_sub(1);
        let notes = &mut notes[chapter];
        let number = notes
            .iter()
            .position(|(existing, _)| existing == key)
            .unwrap_or_else(|| {
                notes.push((key.clone(), 0));
                notes.len() - 1
            });
        let count = &mut notes[number].1;
        uses.push((range, chapter, number, *count));
        *count += 1;
    }
    for key in defs.keys().filter(|key| !seen.contains(*key)) {
        warnings.push(format!("footnote definition [^{key}] is never referenced"));
    }
    let mut edits = Vec::new();
    for (range, chapter, number, index) in uses {
        let (key, total) = &notes[chapter][number];
        let id = format!("{}-{}", chapter + 1, number + 1);
        let html = if mode == "page" {
            if index == 0 {
                let mut note = Replacement::default();
                note.push("<span class=\"footnote-inline\">");
                note.append(&defs[key]);
                note.push("</span>");
                note
            } else {
                format!("<sup class=\"footnote-ref\">{}</sup>", number + 1).into()
            }
        } else {
            let suffix = note_suffix(index, *total);
            format!(
                "<sup class=\"footnote-ref\" id=\"fnref-{id}{suffix}\"><a href=\"#fn-{id}\">{}</a></sup>",
                number + 1
            ).into()
        };
        edits.push((range, html));
    }
    if mode != "page" {
        for (chapter, notes) in notes
            .iter()
            .enumerate()
            .filter(|(_, notes)| !notes.is_empty())
        {
            let mut section = Replacement::from(String::from("\n\n::: footnotes\n"));
            for (i, (key, count)) in notes.iter().enumerate() {
                let id = format!("{}-{}", chapter + 1, i + 1);
                let back = (0..*count)
                    .map(|j| format!("[↩](#fnref-{id}{})", note_suffix(j, *count)))
                    .collect::<Vec<_>>()
                    .join(" ");
                section.push(&format!("{}. <span id=\"fn-{id}\"></span>", i + 1));
                section.append(&defs[key]);
                section.push(&format!(" {back}\n"));
            }
            section.push(":::\n\n");
            let at = chapters
                .get(chapter + 1)
                .copied()
                .unwrap_or(prepared.text.len());
            edits.push((at..at, section));
        }
    }
    prepared.edit_mapped(edits);
}

pub(crate) fn section(prepared: &mut Prepared, name: &str, content: &str) {
    let placeholder = Regex::new(&format!(
        r"(?m)^:{{3,}}[ \t]*{name}[ \t]*\n[ \t\n]*?:{{3,}}[ \t]*(?:\n|$)"
    ))
    .unwrap();
    let span = prepared.spans(&placeholder).into_iter().next().map_or_else(
        || prepared.text.len()..prepared.text.len(),
        |(range, _)| range,
    );
    prepared.edit(vec![(span, format!("\n\n::: {name}\n{content}\n:::\n\n"))]);
}

fn citations(prepared: &mut Prepared, meta: &Mapping, warnings: &mut Vec<String>) {
    let mut bibliography = BTreeMap::new();
    if let Some(map) = meta.get("bibliography").and_then(Value::as_mapping) {
        for (key, item) in map {
            let key = scalar(key);
            let text = item
                .as_str()
                .or_else(|| item.get("text").and_then(Value::as_str));
            if let Some(text) = text {
                bibliography.insert(key, (text, item.get("author").and_then(Value::as_str)));
            } else {
                warnings.push(format!("bibliography entry {key:?} has no text"));
            }
        }
    }
    let mut entries = Vec::<(String, usize)>::new();
    let mut author_only = BTreeSet::new();
    let mut edits = Vec::new();
    for (range, c) in prepared.spans(&CITE) {
        let keys: Vec<_> = CITE_KEY
            .captures_iter(&prepared.text[range.clone()])
            .map(|m| m[1].to_owned())
            .collect();
        if let Some(missing) = keys.iter().find(|k| !bibliography.contains_key(*k)) {
            warnings.push(format!("citation [@{missing}] has no bibliography entry"));
            continue;
        }
        let mut lead = String::new();
        if !c[0].is_empty() {
            if keys.len() != 1 {
                warnings.push("narrative citation takes one key".into());
                continue;
            }
            let key = &keys[0];
            let Some(author) = bibliography[key].1 else {
                warnings.push(format!("narrative citation {key:?} has no author"));
                continue;
            };
            lead = format!("<span class=\"cite-author\">{author}</span>");
            if c[0] == "-" {
                author_only.insert(key.clone());
                edits.push((range, lead));
                continue;
            }
            lead.push(' ');
        }
        let mut links = Vec::new();
        for key in keys {
            let number = entries
                .iter()
                .position(|(entry, _)| *entry == key)
                .unwrap_or_else(|| {
                    entries.push((key, 0));
                    entries.len() - 1
                })
                + 1;
            entries[number - 1].1 += 1;
            links.push(format!(
                "<a id=\"citeref-{number}-{}\" href=\"#cite-{number}\">{number}</a>",
                entries[number - 1].1
            ));
        }
        edits.push((
            range,
            format!(
                "{lead}<span class=\"cite-ref\">[{}]</span>",
                links.join(", ")
            ),
        ));
    }
    if let Some(nocite) = meta.get("nocite").and_then(Value::as_sequence) {
        for key in nocite.iter().map(scalar) {
            if !bibliography.contains_key(&key) {
                warnings.push(format!("nocite key {key:?} has no bibliography entry"));
            } else if !entries.iter().any(|(entry, _)| *entry == key) {
                entries.push((key, 0));
            }
        }
    }
    for key in author_only {
        if !entries.iter().any(|(entry, _)| *entry == key) {
            warnings.push(format!(
                "[-@{key}] names an author but the work is never cited"
            ));
        }
    }
    prepared.edit(edits);
    if !entries.is_empty() {
        let items: Vec<_> = entries
            .iter()
            .enumerate()
            .map(|(i, (key, refs))| {
                let n = i + 1;
                let back: Vec<_> = (1..=*refs)
                    .map(|k| format!("<a class=\"cite-back\" href=\"#citeref-{n}-{k}\"></a>"))
                    .collect();
                let back = if back.is_empty() {
                    String::new()
                } else {
                    format!(" ↩ {}", back.join(", "))
                };
                format!(
                    "{n}. <span id=\"cite-{n}\"></span>{}{back}",
                    bibliography[key].0
                )
            })
            .collect();
        section(prepared, "references", &items.join("\n"));
    }
}

fn glossary(
    prepared: &mut Prepared,
    spec: &Value,
    input: &Input,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let map = if let Some(path) = spec.as_str() {
        source::yaml(&source::read(&input.asset_base.join(path))?)?
    } else if let Some(map) = spec.as_mapping() {
        map.clone()
    } else {
        return Err("glossary: expected a mapping or path".into());
    };
    let mut entries = BTreeMap::new();
    for (key, item) in &map {
        let key = scalar(key);
        if let Some(term) = item.get("term").and_then(Value::as_str) {
            entries.insert(
                key,
                (
                    term,
                    item.get("definition").and_then(Value::as_str).unwrap_or(""),
                    0,
                ),
            );
        } else {
            warnings.push(format!("glossary entry {key:?} has no term"));
        }
    }
    for depth in 0..64 {
        let mut edits = Vec::new();
        for (range, c) in prepared.spans(&GLOSS) {
            let (key, display) = if c[2].is_empty() {
                (&c[1], Some(c[0].as_str()))
            } else {
                (&c[2], None)
            };
            let mut html = Replacement::default();
            let mut label = key.as_str();
            let close = if let Some((term, _, count)) = entries.get_mut(key) {
                label = term;
                *count += 1;
                let id = format!("glossref-{}-{count}", escape(key));
                if display.unwrap_or(term).contains("<a ") {
                    html.push(&format!("<span class=\"gloss-ref\" id=\"{id}\">"));
                    "</span>"
                } else {
                    html.push(&format!(
                        "<a class=\"gloss-ref\" id=\"{id}\" href=\"#gloss-{}\">",
                        escape(key)
                    ));
                    "</a>"
                }
            } else {
                warnings.push(format!("glossary key {key:?} has no entry"));
                ""
            };
            if let Some(display) = display {
                let start = range.start + 1;
                html.copy(prepared, start..start + display.len());
            } else {
                html.push(label);
            }
            html.push(close);
            edits.push((range, html));
        }
        if edits.is_empty() {
            break;
        }
        prepared.edit_mapped(edits);
        if depth == 63 && !prepared.spans(&GLOSS).is_empty() {
            return Err("glossary markers exceed the nesting limit".into());
        }
    }
    if !entries.is_empty() {
        let mut entries: Vec<_> = entries.into_iter().collect();
        entries.sort_by_key(|(_, (term, _, _))| term.to_lowercase());
        let items: Vec<_> = entries.iter().map(|(key, (term, definition, refs))| {
            let key = escape(key);
            let back: Vec<_> = (1..=*refs).map(|n| format!("<a class=\"gloss-back\" href=\"#glossref-{key}-{n}\"></a>")).collect();
            let back = if back.is_empty() { String::new() } else { format!(" ↩ {}", back.join(", ")) };
            format!("<span class=\"gloss-term\" id=\"gloss-{key}\"></span>**{term}** — {definition}{back}")
        }).collect();
        section(prepared, "glossary", &items.join("\n\n"));
    }
    Ok(())
}

pub(crate) fn prepare(
    input: &Input,
    theme: &Theme,
    meta: &Mapping,
    screen: bool,
    warnings: &mut Vec<String>,
) -> Result<Prepared> {
    let mut prepared = Prepared::new(&input.markdown);
    let mode = meta
        .get("footnotes")
        .or_else(|| theme.metadata.get("footnotes"))
        .and_then(Value::as_str)
        .unwrap_or("document");
    if !matches!(mode, "page" | "document" | "chapter") {
        return Err(format!("unknown footnotes mode {mode:?}").into());
    }
    footnotes(
        &mut prepared,
        if screen && mode == "page" {
            "chapter"
        } else {
            mode
        },
        warnings,
    );
    citations(&mut prepared, meta, warnings);
    if let Some(spec) = meta.get("glossary").filter(|spec| !spec.is_null()) {
        glossary(&mut prepared, spec, input, warnings)?;
    }
    crate::timeline::prepare(&mut prepared, input, meta, warnings)?;
    Ok(prepared)
}
