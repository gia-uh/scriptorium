use pulldown_cmark::{CodeBlockKind, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};
use std::borrow::Cow;
use std::ops::Range;

pub(crate) struct Masked<'a> {
    pub text: Cow<'a, str>,
    pub sentinel: Option<char>,
}

impl Masked<'_> {
    pub(crate) fn restore<'e>(&self, event: Event<'e>) -> Event<'e> {
        let Some(mark) = self.sentinel else {
            return event;
        };
        match event {
            Event::Start(tag) => Event::Start(restore_tag(tag, mark)),
            Event::End(end) => Event::End(end),
            Event::Text(text) => Event::Text(restore_cow(text, mark)),
            Event::Code(text) => Event::Code(restore_cow(text, mark)),
            Event::InlineMath(text) => Event::InlineMath(restore_cow(text, mark)),
            Event::DisplayMath(text) => Event::DisplayMath(restore_cow(text, mark)),
            Event::Html(text) => Event::Html(restore_cow(text, mark)),
            Event::InlineHtml(text) => Event::InlineHtml(restore_cow(text, mark)),
            Event::FootnoteReference(text) => Event::FootnoteReference(restore_cow(text, mark)),
            Event::SoftBreak => Event::SoftBreak,
            Event::HardBreak => Event::HardBreak,
            Event::Rule => Event::Rule,
            Event::TaskListMarker(checked) => Event::TaskListMarker(checked),
        }
    }
}

fn restore_cow<'e>(text: CowStr<'e>, mark: char) -> CowStr<'e> {
    if text.as_ref().contains(mark) {
        text.as_ref().replace(mark, "$").into()
    } else {
        text
    }
}

fn restore_tag(tag: Tag<'_>, mark: char) -> Tag<'_> {
    match tag {
        Tag::Heading {
            level,
            id,
            classes,
            attrs,
        } => Tag::Heading {
            level,
            id: id.map(|value| restore_cow(value, mark)),
            classes: classes
                .into_iter()
                .map(|value| restore_cow(value, mark))
                .collect(),
            attrs: attrs
                .into_iter()
                .map(|(key, value)| {
                    (
                        restore_cow(key, mark),
                        value.map(|value| restore_cow(value, mark)),
                    )
                })
                .collect(),
        },
        Tag::CodeBlock(CodeBlockKind::Fenced(info)) => {
            Tag::CodeBlock(CodeBlockKind::Fenced(restore_cow(info, mark)))
        }
        Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        } => Tag::Link {
            link_type,
            dest_url: restore_cow(dest_url, mark),
            title: restore_cow(title, mark),
            id: restore_cow(id, mark),
        },
        Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        } => Tag::Image {
            link_type,
            dest_url: restore_cow(dest_url, mark),
            title: restore_cow(title, mark),
            id: restore_cow(id, mark),
        },
        Tag::FootnoteDefinition(name) => Tag::FootnoteDefinition(restore_cow(name, mark)),
        other => other,
    }
}

fn in_table(text: &str, range: &Range<usize>) -> bool {
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut end = 0usize;
    for (event, span) in Parser::new_ext(text, Options::ENABLE_TABLES).into_offset_iter() {
        if matches!(event, Event::Start(Tag::Table(_))) {
            if depth == 0 {
                start = span.start;
                end = span.end;
            } else {
                start = start.min(span.start);
                end = end.max(span.end);
            }
            depth += 1;
        } else if depth > 0 {
            start = start.min(span.start);
            end = end.max(span.end);
            if matches!(event, Event::End(TagEnd::Table)) {
                depth -= 1;
                if depth == 0 && start <= range.start && range.end <= end {
                    return true;
                }
            }
        }
    }
    false
}

pub(crate) fn inner<'a>(text: &'a str, range: &Range<usize>, display: bool) -> Cow<'a, str> {
    let width = if display { 2 } else { 1 };
    let start = range.start.saturating_add(width);
    let end = range.end.saturating_sub(width);
    let span = if start <= end && end <= text.len() {
        text.get(start..end).unwrap_or(&text[range.clone()])
    } else {
        &text[range.clone()]
    };
    if span.contains("\\|") && in_table(text, range) {
        Cow::Owned(span.replace("\\|", "|"))
    } else {
        Cow::Borrowed(span)
    }
}

struct Span {
    range: Range<usize>,
    display: bool,
}

fn merge(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(last) = merged.last_mut().filter(|last| last.end >= range.start) {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

fn inline_link_ranges(source: &str, range: &Range<usize>) -> Vec<Range<usize>> {
    let bytes = source.as_bytes();
    let mut index = range.start;
    if bytes.get(index) == Some(&b'!') {
        index += 1;
    }
    if bytes.get(index) != Some(&b'[') {
        return Vec::new();
    }
    index += 1;
    let mut depth = 1usize;
    while index < range.end {
        match bytes[index] {
            b'\\' => index = (index + 2).min(range.end),
            b'`' => {
                index = code_span_end(source, index)
                    .filter(|&end| end <= range.end)
                    .unwrap_or(index + 1);
            }
            b'[' => {
                depth += 1;
                index += 1;
            }
            b']' => {
                depth -= 1;
                index += 1;
                if depth == 0 {
                    break;
                }
            }
            _ => index += 1,
        }
    }
    if depth != 0 || bytes.get(index) != Some(&b'(') {
        return Vec::new();
    }
    index += 1;
    while index < range.end && matches!(bytes[index], b' ' | b'\t' | b'\n' | b'\r') {
        index += 1;
    }
    let dest_start = index;
    if bytes.get(index) == Some(&b'<') {
        index += 1;
        while index < range.end {
            match bytes[index] {
                b'\\' => index = (index + 2).min(range.end),
                b'>' => {
                    index += 1;
                    break;
                }
                _ => index += 1,
            }
        }
    } else {
        let mut parens = 0usize;
        while index < range.end {
            match bytes[index] {
                b'\\' => index = (index + 2).min(range.end),
                b'(' => {
                    parens += 1;
                    index += 1;
                }
                b')' if parens > 0 => {
                    parens -= 1;
                    index += 1;
                }
                b')' | b' ' | b'\t' | b'\n' | b'\r' => break,
                _ => index += 1,
            }
        }
    }
    let mut ranges = Vec::new();
    if dest_start < index {
        ranges.push(dest_start..index);
    }
    while index < range.end && matches!(bytes[index], b' ' | b'\t' | b'\n' | b'\r') {
        index += 1;
    }
    if matches!(bytes.get(index), Some(b'"' | b'\'' | b'(')) {
        let close = match bytes[index] {
            b'"' => b'"',
            b'\'' => b'\'',
            _ => b')',
        };
        let title_start = index;
        index += 1;
        while index < range.end {
            match bytes[index] {
                b'\\' => index = (index + 2).min(range.end),
                byte if byte == close => {
                    index += 1;
                    break;
                }
                _ => index += 1,
            }
        }
        ranges.push(title_start..index);
    }
    ranges
}

fn reference_definition_ranges(source: &str, shields: &[Range<usize>]) -> Vec<Range<usize>> {
    let bytes = source.as_bytes();
    let mut ranges = Vec::new();
    let mut line_start = 0usize;
    for line in source.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        let trimmed = content.trim_start_matches(' ');
        let indent = content.len() - trimmed.len();
        let line_end = line_start + content.len();
        let in_shield = shields
            .iter()
            .any(|shield| shield.start <= line_start && line_start < shield.end);
        if !in_shield
            && indent <= 3
            && trimmed.starts_with('[')
            && !trimmed.starts_with("[^")
            && let Some(close) = trimmed.find("]:")
        {
            let mut index = line_start + indent + close + 2;
            while index < line_end && matches!(bytes[index], b' ' | b'\t') {
                index += 1;
            }
            let dest_start = index;
            if bytes.get(index) == Some(&b'<') {
                index += 1;
                while index < line_end {
                    match bytes[index] {
                        b'\\' => index = (index + 2).min(line_end),
                        b'>' => {
                            index += 1;
                            break;
                        }
                        _ => index += 1,
                    }
                }
            } else {
                while index < line_end && !matches!(bytes[index], b' ' | b'\t' | b'\r') {
                    index += 1;
                }
            }
            if dest_start < index {
                ranges.push(dest_start..index);
            }
            while index < line_end && matches!(bytes[index], b' ' | b'\t') {
                index += 1;
            }
            if matches!(bytes.get(index), Some(b'"' | b'\'' | b'(')) {
                let close = match bytes[index] {
                    b'"' => b'"',
                    b'\'' => b'\'',
                    _ => b')',
                };
                let title_start = index;
                index += 1;
                while index < line_end {
                    match bytes[index] {
                        b'\\' => index = (index + 2).min(line_end),
                        byte if byte == close => {
                            index += 1;
                            break;
                        }
                        _ => index += 1,
                    }
                }
                ranges.push(title_start..index);
            }
        }
        line_start += line.len();
    }
    ranges
}

fn shield_ranges(source: &str, options: Options) -> Vec<Range<usize>> {
    let mut options = options;
    options.remove(Options::ENABLE_MATH);
    let mut ranges = Vec::new();
    let mut links = Vec::new();
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_))
            | Event::Start(Tag::HtmlBlock)
            | Event::Code(_)
            | Event::Html(_)
            | Event::InlineHtml(_) => ranges.push(range),
            Event::Start(Tag::Link { link_type, .. } | Tag::Image { link_type, .. }) => {
                if matches!(link_type, LinkType::Autolink | LinkType::Email) {
                    links.push(range);
                } else if link_type == LinkType::Inline {
                    links.extend(inline_link_ranges(source, &range));
                }
            }
            _ => {}
        }
    }
    let definitions = reference_definition_ranges(source, &ranges);
    ranges.extend(links);
    ranges.extend(definitions);
    merge(ranges)
}

fn is_escaped(bytes: &[u8], at: usize) -> bool {
    let mut slashes = 0;
    let mut index = at;
    while index > 0 && bytes[index - 1] == b'\\' {
        slashes += 1;
        index -= 1;
    }
    slashes % 2 == 1
}

fn find_newline(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(bytes.len(), |offset| from + offset)
}

fn line_start(bytes: &[u8], at: usize) -> usize {
    bytes[..at]
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |offset| offset + 1)
}

fn at_line_content_start(bytes: &[u8], at: usize) -> bool {
    let start = line_start(bytes, at);
    bytes[start..at].iter().all(|&byte| byte == b' ') && at - start <= 3
}

fn atx_heading(line: &str) -> bool {
    let bytes = line.as_bytes();
    let hashes = bytes.iter().take_while(|&&byte| byte == b'#').count();
    (1..=6).contains(&hashes)
        && bytes
            .get(hashes)
            .is_none_or(|&byte| byte == b' ' || byte == b'\t')
}

fn fence_start(line: &str) -> bool {
    let bytes = line.as_bytes();
    [b'`', b'~']
        .into_iter()
        .any(|marker| bytes.iter().take_while(|&&byte| byte == marker).count() >= 3)
}

fn component_start(line: &str) -> bool {
    line.trim_start_matches([' ', '\t']).starts_with(":::")
}

fn is_thematic_break(line: &str) -> bool {
    let chars: Vec<_> = line
        .chars()
        .filter(|&ch| ch == ' ' || ch == '\t' || ch == '-' || ch == '*' || ch == '_')
        .collect();
    let marks: Vec<_> = chars
        .iter()
        .copied()
        .filter(|&ch| ch != ' ' && ch != '\t')
        .collect();
    marks.len() >= 3
        && marks.iter().all(|&ch| Some(ch) == marks.first().copied())
        && chars.len() == line.chars().count()
}

fn is_list_marker(line: &str) -> bool {
    let bytes = line.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if matches!(first, b'-' | b'+' | b'*') {
        return bytes.len() == 1 || matches!(bytes[1], b' ' | b'\t');
    }
    let digits = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    digits > 0
        && digits <= 9
        && matches!(bytes.get(digits), Some(b'.' | b')'))
        && (bytes.len() == digits + 1 || matches!(bytes[digits + 1], b' ' | b'\t'))
}

fn line_breaks_paragraph(raw: &str) -> bool {
    if raw.trim().is_empty() {
        return true;
    }
    let trimmed = raw.trim_start_matches([' ', '\t']);
    let indent = raw.len() - trimmed.len();
    if indent > 3 {
        return false;
    }
    atx_heading(trimmed)
        || fence_start(trimmed)
        || component_start(trimmed)
        || trimmed.trim_end() == "\\newpage"
        || trimmed.starts_with('>')
        || is_thematic_break(trimmed)
        || is_list_marker(trimmed)
}

fn block_display_end(source: &str, at: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let line_end = find_newline(bytes, at);
    let opening = &source[at..line_end];
    let trimmed = opening.trim_end_matches([' ', '\t']);
    if trimmed.len() > 3 && trimmed.ends_with("$$") {
        let closing = at + trimmed.len() - 2;
        if closing > at + 2 {
            return Some(closing + 2);
        }
    }
    let mut pos = line_end;
    while pos < bytes.len() {
        if bytes[pos] != b'\n' {
            break;
        }
        pos += 1;
        if pos >= bytes.len() {
            break;
        }
        let end = find_newline(bytes, pos);
        let raw = &source[pos..end];
        let trimmed_line = raw.trim();
        if trimmed_line.len() >= 2 && trimmed_line.ends_with("$$") {
            let trailing = raw.len() - raw.trim_end_matches([' ', '\t']).len();
            let closing = end.saturating_sub(trailing + 2);
            if closing > at + 2 && closing >= pos {
                return Some(closing + 2);
            }
        }
        pos = end;
    }
    None
}

fn inline_display_end(source: &str, at: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut index = at + 2;
    while index + 1 < bytes.len() {
        if bytes[index] == b'\n' {
            let next = index + 1;
            if next >= bytes.len() {
                return None;
            }
            let end = find_newline(bytes, next);
            let raw = &source[next..end];
            if raw.trim().is_empty() {
                return None;
            }
            let trimmed = raw.trim_start_matches([' ', '\t']);
            let indent = raw.len() - trimmed.len();
            if indent <= 3
                && (atx_heading(trimmed)
                    || fence_start(trimmed)
                    || component_start(trimmed)
                    || trimmed.trim_end() == "\\newpage")
            {
                return None;
            }
        }
        if bytes[index] == b'$' && !is_escaped(bytes, index) {
            if bytes.get(index + 1) == Some(&b'$') && index > at + 2 {
                return Some(index + 2);
            }
        }
        index += 1;
    }
    None
}

fn currency_opening(bytes: &[u8], open: usize, close: usize) -> bool {
    if !bytes
        .get(open + 1)
        .is_some_and(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    let previous = close
        .checked_sub(1)
        .and_then(|index| bytes.get(index))
        .copied();
    let next = bytes.get(close + 1).copied();
    previous.is_some_and(|byte| byte.is_ascii_whitespace())
        || next.is_some_and(|byte| byte.is_ascii_digit())
}

fn inline_single_end(source: &str, at: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut index = at + 1;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            let next = index + 1;
            if next >= bytes.len() {
                return None;
            }
            let end = find_newline(bytes, next);
            let raw = &source[next..end];
            if line_breaks_paragraph(raw) {
                return None;
            }
        }
        if bytes[index] == b'$' && !is_escaped(bytes, index) && index > at + 1 {
            if currency_opening(bytes, at, index) {
                return None;
            }
            return Some(index + 1);
        }
        index += 1;
    }
    None
}

fn code_span_end(source: &str, at: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let count = bytes[at..].iter().take_while(|&&byte| byte == b'`').count();
    let mut index = at + count;
    while index < bytes.len() {
        if bytes[index] == b'`' {
            let closing = bytes[index..]
                .iter()
                .take_while(|&&byte| byte == b'`')
                .count();
            if closing == count {
                return Some(index + closing);
            }
            index += closing;
        } else {
            index += 1;
        }
    }
    None
}

fn math_spans(source: &str, shields: &[Range<usize>]) -> Vec<Span> {
    let bytes = source.as_bytes();
    let mut spans = Vec::new();
    let mut index = 0;
    let mut shield_index = 0;
    while index < bytes.len() {
        while shield_index < shields.len() && shields[shield_index].end <= index {
            shield_index += 1;
        }
        if shields
            .get(shield_index)
            .is_some_and(|range| range.start <= index)
        {
            index = shields[shield_index].end;
            continue;
        }
        match bytes[index] {
            b'\\' => {
                if bytes
                    .get(index + 1)
                    .is_some_and(|byte| byte.is_ascii_punctuation())
                {
                    index += 2;
                } else {
                    index += 1;
                }
            }
            b'`' => {
                if let Some(end) = code_span_end(source, index) {
                    index = end;
                } else {
                    index += 1;
                }
            }
            b'$' => {
                if bytes.get(index + 1) == Some(&b'$') {
                    if at_line_content_start(bytes, index) {
                        if let Some(end) = block_display_end(source, index) {
                            spans.push(Span {
                                range: index..end,
                                display: true,
                            });
                            index = end;
                            continue;
                        }
                    }
                    if let Some(end) = inline_display_end(source, index) {
                        spans.push(Span {
                            range: index..end,
                            display: true,
                        });
                        index = end;
                        continue;
                    }
                    index += 2;
                } else if let Some(end) = inline_single_end(source, index) {
                    spans.push(Span {
                        range: index..end,
                        display: false,
                    });
                    index = end;
                } else {
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }
    spans
}

fn choose_sentinel(source: &str) -> char {
    let bytes = source.as_bytes();
    [0x01u8, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]
        .into_iter()
        .chain(0x0e..=0x1f)
        .find(|&byte| !bytes.contains(&byte))
        .unwrap_or(0x01) as char
}

pub(crate) fn mask_math<'a>(source: &'a str, options: Options) -> Masked<'a> {
    let shields = shield_ranges(source, options);
    let spans = math_spans(source, &shields);
    let mut bytes = source.as_bytes().to_vec();
    let mut changed = false;
    for span in &spans {
        let width = if span.display { 2 } else { 1 };
        let start = span.range.start + width;
        let end = span.range.end.saturating_sub(width);
        if start < end && end <= bytes.len() {
            for byte in &mut bytes[start..end] {
                if *byte != b'a' {
                    changed = true;
                }
                *byte = b'a';
            }
        }
    }
    let mut protected: Vec<Range<usize>> = shields;
    protected.extend(spans.iter().map(|span| span.range.clone()));
    let protected = merge(protected);
    let mut sentinel = None;
    let mut index = 0;
    let mut protected_index = 0;
    while index < bytes.len() {
        while protected_index < protected.len() && protected[protected_index].end <= index {
            protected_index += 1;
        }
        if protected
            .get(protected_index)
            .is_some_and(|range| range.start <= index)
        {
            index = protected[protected_index].end;
            continue;
        }
        if bytes[index] == b'$' && !is_escaped(&bytes, index) {
            let mark = *sentinel.get_or_insert_with(|| choose_sentinel(source));
            bytes[index] = mark as u8;
            changed = true;
        }
        index += 1;
    }
    if !changed {
        return Masked {
            text: Cow::Borrowed(source),
            sentinel,
        };
    }
    Masked {
        text: Cow::Owned(String::from_utf8(bytes).expect("math masking preserves UTF-8")),
        sentinel,
    }
}
