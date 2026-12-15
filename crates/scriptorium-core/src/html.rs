use html5gum::{DefaultEmitter, StartTag, Token, Tokenizer};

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
