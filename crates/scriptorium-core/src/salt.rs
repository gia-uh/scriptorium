//! Serialization used by the legacy per-file freeze keys.
use crate::execute::repr;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(`{3,}|~{3,})(.*)$").unwrap());
static COMPONENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(:{3,})\s*(.*?)\s*$").unwrap());
static ATTR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([#.][\w-]+)|([\w][\w-]*)=("[^"]*"|'[^']*'|\S+)"#).unwrap());
static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
static PARAGRAPH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n\s*\n").unwrap());
static ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s{0,3}(?:\d+[.)]|[-*+])\s").unwrap());
static INDENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?: {2,}|\t)\S").unwrap());

#[derive(Default)]
struct Intervals {
    salts: Vec<String>,
    entries: Vec<String>,
}

impl Intervals {
    fn close(&mut self) {
        self.salts.push(format!(
            "{:x}",
            Sha256::digest(self.entries.join("\0").as_bytes())
        ));
        self.entries.clear();
    }

    fn push(&mut self, text: &str) {
        if text.trim() == r"\newpage" {
            self.close();
        } else if !text.trim().is_empty() {
            self.entries.push(format!("[{}]", repr(text)));
        }
    }

    fn flush(&mut self, lines: &mut Vec<&str>) {
        let source = lines.join("\n");
        let source = COMMENT.replace_all(&source, "");
        let mut list = Vec::new();
        for block in PARAGRAPH.split(&source) {
            if ITEM.is_match(block) || (!list.is_empty() && INDENT.is_match(block)) {
                list.push(block);
            } else {
                if !list.is_empty() {
                    self.push(&list.join("\n\n"));
                    list.clear();
                }
                self.push(block);
            }
        }
        if !list.is_empty() {
            self.push(&list.join("\n\n"));
        }
        lines.clear();
    }

    fn markdown(&mut self, lines: &[&str]) {
        let mut lines = lines.iter().copied();
        let mut prose = Vec::new();
        while let Some(line) = lines.next() {
            let Some(open) = CODE.captures(line) else {
                prose.push(line);
                continue;
            };
            self.flush(&mut prose);
            let fence = open[1].as_bytes();
            let mut body = Vec::new();
            for line in lines.by_ref() {
                let close = line.trim_end().as_bytes();
                if close.len() >= fence.len() && close.iter().all(|&b| b == fence[0]) {
                    break;
                }
                body.push(line);
            }
            self.entries
                .push(format!("[{}, {}]", repr(&open[2]), repr(&body.join("\n"))));
        }
        self.flush(&mut prose);
    }

    fn component(&mut self, info: &str, body: &[&str]) {
        let (head, attrs) = info.split_once('{').unwrap_or((info, ""));
        let mut words = head.split_whitespace();
        let name = words.next().unwrap_or("");
        if name == "newpage" {
            self.close();
            return;
        }
        let mut mods: Vec<_> = words.map(repr).collect();
        let mut fields = Vec::<(&str, &str)>::new();
        for cap in ATTR.captures_iter(attrs) {
            let (key, value) = if let Some(flag) = cap.get(1) {
                let flag = flag.as_str();
                if let Some(id) = flag.strip_prefix('#') {
                    ("id", id)
                } else {
                    mods.push(repr(&flag[1..]));
                    continue;
                }
            } else {
                let key = cap.get(2).unwrap().as_str();
                let value = cap.get(3).unwrap().as_str();
                let value = if value.starts_with(['"', '\'']) {
                    &value[1..value.len() - 1]
                } else {
                    value
                };
                (key, value)
            };
            if let Some(field) = fields.iter_mut().find(|field| field.0 == key) {
                field.1 = value;
            } else {
                fields.push((key, value));
            }
        }
        let fields = fields
            .iter()
            .map(|(key, value)| format!("{}: {}", repr(key), repr(value)))
            .collect::<Vec<_>>()
            .join(", ");
        self.entries.push(format!(
            "('container', {}, [{}], {{{fields}}}, {})",
            repr(name),
            mods.join(", "),
            repr(&body.join("\n"))
        ));
    }
}

pub(crate) fn file_salts(source: &str) -> Vec<String> {
    let mut intervals = Intervals::default();
    let mut lines = source.split('\n');
    let mut prose = Vec::new();
    while let Some(line) = lines.next() {
        let Some(open) = COMPONENT.captures(line).filter(|open| !open[2].is_empty()) else {
            prose.push(line);
            continue;
        };
        intervals.markdown(&prose);
        prose.clear();
        let mut stack = vec![open[1].len()];
        let mut body = Vec::new();
        for line in lines.by_ref() {
            if let Some(fence) = COMPONENT.captures(line) {
                if !fence[2].is_empty() {
                    stack.push(fence[1].len());
                } else if fence[1].len() >= *stack.last().unwrap() {
                    stack.pop();
                    if stack.is_empty() {
                        break;
                    }
                }
            }
            body.push(line);
        }
        intervals.component(&open[2], &body);
    }
    intervals.markdown(&prose);
    intervals.close();
    intervals.salts
}

#[cfg(test)]
mod tests {
    #[test]
    fn documented_file_salt() {
        assert_eq!(
            super::file_salts("Alpha\n\nBeta"),
            ["9ed7e6d52f4deb21ea5c43f6efd813b9ceb445bc84194917922f7f390e628a8c"]
        );
    }
}
