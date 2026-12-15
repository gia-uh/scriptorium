use html5gum::{DefaultEmitter, StartTag, Token, Tokenizer};
use pulldown_cmark::{Event, Options, Parser, Tag};
use regex::Regex;
use std::{borrow::Cow, sync::LazyLock};

static BLOCK_OPEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^<((?i-u:pre|style|script|textarea))[ \t\r\n\x0c>]").unwrap());
static BLOCK_CLOSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"</(?i-u:pre|style|script|textarea)>").unwrap());

pub(crate) fn raw_text_open(line: &str) -> Option<&str> {
    let unindented = line.trim_start_matches(' ');
    if line.len() - unindented.len() > 3 {
        return None;
    }
    BLOCK_OPEN
        .captures(unindented)?
        .get(1)
        .map(|name| name.as_str())
}

pub(crate) fn raw_text_closes(line: &str, name: &str) -> bool {
    BLOCK_CLOSE
        .find_iter(line)
        .any(|tag| tag.as_str()[2..tag.len() - 1].eq_ignore_ascii_case(name))
}

pub(crate) fn markdown_input(source: &str, options: Options) -> Cow<'_, str> {
    let mixed_case = BLOCK_CLOSE
        .find_iter(source)
        .filter(|m| m.as_str().bytes().any(|b| b.is_ascii_uppercase()));
    let mut probe = Cow::Borrowed(source);
    for m in mixed_case {
        probe
            .to_mut()
            .replace_range(m.range(), &m.as_str().to_ascii_lowercase());
    }
    if matches!(probe, Cow::Borrowed(_)) {
        return probe;
    }

    // Pulldown recognizes these block openers regardless of case, but searches
    // for a lowercase closer. Use its block boundaries to exclude closures in
    // code, comments, other raw contexts, and inline HTML from the parse copy.
    let mut input = Cow::Borrowed(source);
    for (event, range) in Parser::new_ext(&probe, options).into_offset_iter() {
        if !matches!(event, Event::Start(Tag::HtmlBlock)) {
            continue;
        }
        let block = &probe[range.clone()];
        let Some(open) = BLOCK_OPEN.captures(block) else {
            continue;
        };
        let name = open[1].to_ascii_lowercase();
        let close = format!("</{name}>");
        if let Some(at) = block.find(&close) {
            let span = range.start + at..range.start + at + close.len();
            if source[span.clone()] != close {
                input.to_mut().replace_range(span, &close);
            }
        }
    }
    input
}

pub(crate) fn tokens(html: &str) -> impl Iterator<Item = Token<usize>> + '_ {
    let mut emitter = DefaultEmitter::new_with_span();
    emitter.naively_switch_states(true);
    Tokenizer::new_with_emitter(html, emitter).map(|token| match token {
        Ok(token) => token,
        Err(never) => match never {},
    })
}

pub(crate) fn start_tags(html: &str) -> impl Iterator<Item = StartTag<usize>> + '_ {
    tokens(html).filter_map(|token| match token {
        Token::StartTag(tag) => Some(tag),
        _ => None,
    })
}

pub(crate) fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("HTML tokens from UTF-8 input must be UTF-8")
}

pub(crate) fn attr<'a>(tag: &'a StartTag<usize>, name: &[u8]) -> Option<&'a str> {
    tag.attributes.get(name).map(|value| text(value))
}

pub(crate) fn asset_attribute(tag: &[u8], key: &[u8]) -> bool {
    match key {
        b"src" => matches!(tag, b"img" | b"audio" | b"video" | b"source" | b"script"),
        b"poster" => tag == b"video",
        b"data" => tag == b"object",
        _ => false,
    }
}

pub(crate) fn tag_starts(html: &str, name: &[u8]) -> std::collections::BTreeSet<usize> {
    start_tags(html)
        .filter(|tag| tag.name.as_slice() == name)
        .map(|tag| tag.span.start)
        .collect()
}

pub(crate) fn without_comments(mut html: String) -> String {
    if html.contains("<!--") {
        let comments: Vec<_> = tokens(&html)
            .filter_map(|token| match token {
                Token::Comment(comment) if html[comment.span.start..].starts_with("<!--") => {
                    Some(comment.span.start..comment.span.end)
                }
                _ => None,
            })
            .collect();
        for comment in comments.into_iter().rev() {
            html.replace_range(comment, "");
        }
    }
    html
}
