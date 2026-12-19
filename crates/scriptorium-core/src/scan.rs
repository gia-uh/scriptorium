use crate::html;
use regex::Regex;
use serde_yaml::Mapping;
use std::{ops::Range, sync::LazyLock};

pub(crate) enum Kind<'a> {
    Markdown(&'a str),
    Break,
    Component(&'a str, &'a str, usize),
}

pub(crate) struct Node<'a> {
    pub kind: Kind<'a>,
    pub range: Range<usize>,
}

fn delimiter(line: &str, ch: u8) -> Option<(usize, &str)> {
    let count = line.bytes().take_while(|&b| b == ch).count();
    (count >= 3).then(|| (count, line[count..].trim()))
}

pub(crate) fn opens_comment(line: &str) -> bool {
    let Some(first) = line.find("<!--") else {
        return false;
    };
    let code: Vec<_> = if line[..first].contains('`') {
        pulldown_cmark::Parser::new(line)
            .into_offset_iter()
            .filter_map(|(event, range)| {
                matches!(event, pulldown_cmark::Event::Code(_)).then_some(range)
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut closed = 0;
    for (at, _) in line.match_indices("<!--") {
        if at < closed || code.iter().any(|span| span.contains(&at)) {
            continue;
        }
        let Some(end) = line[at + 4..].find("-->") else {
            return true;
        };
        closed = at + 7 + end;
    }
    false
}

/// Find nested checkpoint openers and inline literals that span directive lines.
pub(crate) fn checkpoint_context(text: &str) -> (Option<usize>, Vec<Range<usize>>) {
    use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};

    static CONTAINER_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[ \t]|>[ \t]?|(?:[-+*]|[0-9]{1,9}[.)])[ \t]+)+$").unwrap()
    });
    let mut depth = 0;
    let mut code_block = false;
    let mut literals = Vec::new();
    for (event, range) in Parser::new(text).into_offset_iter() {
        match event {
            Event::Start(Tag::BlockQuote(_) | Tag::Item) => depth += 1,
            Event::End(TagEnd::BlockQuote(_) | TagEnd::Item) => depth -= 1,
            Event::Start(Tag::CodeBlock(kind)) => {
                code_block = true;
                if depth > 0 || matches!(kind, CodeBlockKind::Indented) {
                    let line_start = text[..range.start].rfind('\n').map_or(0, |at| at + 1);
                    literals.push(line_start..range.end);
                }
            }
            Event::End(TagEnd::CodeBlock) => code_block = false,
            Event::Code(_) | Event::InlineHtml(_) => literals.push(range.start + 1..range.end),
            Event::Text(_) if depth > 0 && !code_block => {
                let before = &text[..range.start];
                let line_start = before.rfind('\n').map_or(0, |at| at + 1);
                // A column-zero directive can end a list or quote even when
                // CommonMark treats it as lazy paragraph continuation.
                if CONTAINER_PREFIX.is_match(&before[line_start..])
                    && delimiter(text[range.start..].lines().next().unwrap_or(""), b':')
                        .is_some_and(|(_, info)| {
                            info.split_whitespace().next() == Some("checkpoint")
                        })
                {
                    return (Some(range.start), literals);
                }
            }
            _ => {}
        }
    }
    (None, literals)
}

pub(crate) fn scan(text: &str) -> Vec<Node<'_>> {
    scan_with_literals(text, &[])
}

pub(crate) fn scan_with_literals<'a>(text: &'a str, literals: &[Range<usize>]) -> Vec<Node<'a>> {
    let mut nodes = Vec::new();
    let mut start = 0;
    let mut end = 0;
    let mut code = None;
    let mut comment = false;
    let mut raw_text = None;
    let mut stack = Vec::new();
    let mut component = None;
    let mut literals = literals.iter().peekable();
    for line in text.split_inclusive('\n') {
        let offset = end;
        end += line.len();
        while literals.peek().is_some_and(|range| range.end <= offset) {
            literals.next();
        }
        if literals.peek().is_some_and(|range| range.contains(&offset)) {
            continue;
        }
        let trimmed = line.trim();
        // A raw HTML block owns whole lines through its matching closing tag.
        // Leave those bytes in the Markdown slice, including any delimiters.
        if let Some(name) = raw_text {
            if html::raw_text_closes(line, name) {
                raw_text = None;
            }
            continue;
        }
        if comment {
            comment = !line.contains("-->");
            continue;
        }
        let fence = [96, b'~']
            .into_iter()
            .find_map(|ch| delimiter(line.trim_start(), ch).map(|(n, tail)| (ch, n, tail)));
        if let Some((ch, n)) = code {
            if let Some((end_ch, end_n, "")) = fence {
                if ch == end_ch && end_n >= n {
                    code = None;
                }
            }
            continue;
        }
        if let Some((ch, n, _)) = fence {
            code = Some((ch, n));
            continue;
        }
        if opens_comment(line) {
            comment = true;
            continue;
        }
        if let Some(name) = html::raw_text_open(line) {
            if !html::raw_text_closes(line, name) {
                raw_text = Some(name);
            }
            continue;
        }
        let is_break = trimmed == r"\newpage";
        let fence = delimiter(line, b':');
        if stack.is_empty() && (is_break || fence.is_some_and(|(_, info)| !info.is_empty())) {
            if start < offset {
                nodes.push(Node {
                    kind: Kind::Markdown(&text[start..offset]),
                    range: start..offset,
                });
            }
            if is_break || fence.is_some_and(|(_, info)| info == "newpage") {
                start = end;
                nodes.push(Node {
                    kind: Kind::Break,
                    range: offset..start,
                });
                continue;
            }
            let (n, info) = fence.unwrap();
            stack.push(n);
            component = Some((offset, info, end));
            continue;
        }
        if let Some((n, info)) = fence {
            if !stack.is_empty() {
                if !info.is_empty() {
                    stack.push(n);
                } else if n >= *stack.last().unwrap() {
                    stack.pop();
                    if stack.is_empty() {
                        let (open, info, body) = component.take().unwrap();
                        start = end;
                        nodes.push(Node {
                            kind: Kind::Component(info, &text[body..offset], body),
                            range: open..start,
                        });
                    }
                }
            }
        }
    }
    if let Some((open, info, body)) = component {
        nodes.push(Node {
            kind: Kind::Component(info, &text[body..], body),
            range: open..text.len(),
        });
    } else if start < text.len() {
        nodes.push(Node {
            kind: Kind::Markdown(&text[start..]),
            range: start..text.len(),
        });
    }
    nodes
}

static ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([#.][\w:-]+)|([\w-]+)=(?:"([^"]*)"|'([^']*)'|([^\s}]+))"#).unwrap()
});

pub(crate) fn attributes(info: &str) -> (&str, Vec<String>, Mapping) {
    let (main, tail) = info.split_once('{').unwrap_or((info, ""));
    let mut words = main.split_whitespace();
    let name = words.next().unwrap_or("");
    let mut mods: Vec<_> = words.map(str::to_owned).collect();
    let mut attrs = Mapping::new();
    for c in ATTR.captures_iter(tail) {
        if let Some(value) = c.get(1) {
            let value = value.as_str();
            if let Some(id) = value.strip_prefix('#') {
                attrs.insert("id".into(), id.into());
            } else {
                mods.push(value[1..].into());
            }
        } else {
            let value = c.iter().skip(3).flatten().next().unwrap().as_str();
            attrs.insert(c[2].into(), value.into());
        }
    }
    (name, mods, attrs)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code {
    pub source: String,
    pub language: String,
    pub run: bool,
    pub continuation: bool,
    pub echo: bool,
    pub export: Option<String>,
    pub fragment: Option<String>,
    pub append: Option<String>,
    pub output: String,
    pub caption: Option<String>,
    pub id: Option<String>,
    pub title: Option<String>,
    pub origin: Option<crate::Origin>,
}

impl Code {
    pub(crate) fn parse(
        info: &str,
        source: String,
        origin: Option<crate::Origin>,
        stem: &str,
    ) -> Self {
        let info = info.trim();
        let quarto = info.starts_with('{');
        let normalized;
        let info = if quarto {
            let inner = info.trim_start_matches('{').trim_end_matches('}');
            let (lang, rest) = inner.split_once(char::is_whitespace).unwrap_or((inner, ""));
            normalized = format!("{lang} {{{rest}}}");
            &normalized
        } else {
            info
        };
        let (lang, _, attrs) = attributes(info);
        let tail = info
            .split_once('{')
            .map_or("", |(_, tail)| tail.trim_end_matches('}'));
        let flags = ATTR.replace_all(tail, "");
        let flag = |name| flags.split_whitespace().any(|flag| flag == name);
        let attr = |name| {
            attrs
                .get(name)
                .and_then(serde_yaml::Value::as_str)
                .map(str::to_owned)
        };
        let export = attr("export").or_else(|| {
            flag("export").then(|| {
                let ext = match lang {
                    "py" | "python" => "py",
                    "bash" | "sh" => "sh",
                    "node" | "js" => "js",
                    _ => "txt",
                };
                format!("{stem}.{ext}")
            })
        });
        Self {
            source,
            language: lang.into(),
            run: quarto || flag("run"),
            continuation: flag("continue"),
            echo: attr("echo").as_deref() != Some("false"),
            export,
            fragment: attr("name"),
            append: attr("append"),
            output: attr("output").unwrap_or_else(|| if quarto { "code" } else { "asis" }.into()),
            caption: attr("caption"),
            id: attr("id"),
            title: attr("title"),
            origin,
        }
    }
}
