use crate::{
    Input, Result, escape,
    prepare::{Prepared, section},
    scalar, source,
};
use regex::Regex;
use serde_yaml::{Mapping, Value};
use std::{collections::BTreeMap, sync::LazyLock};

static MARKERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\[([^\[\]]*)\]\{>([^}]*)\}|\[>([^\]]*)\]").unwrap());
static INLINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)^(\d+ BCE|[−-]?\d+(?:-\d{2}(?:-\d{2})?)?)(?: "([^"]*)")?(?: ([\w][\w-]*))? *: *(.+)$"#).unwrap()
});
static DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([−-]?)([0-9]+)(?:-([0-9]{2})(?:-([0-9]{2}))?)?$").unwrap());
static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w][\w-]*$").unwrap());
static NON_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\W").unwrap());
static OPEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^:{3,}[ \t]*timeline[ \t]*$").unwrap());

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Date {
    year: i64,
    month: u8,
    day: u8,
}

impl Date {
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if let Some(year) = value.strip_suffix(" BCE") {
            return Some(Self {
                year: -year.trim().parse::<i64>().ok()?,
                month: 0,
                day: 0,
            });
        }
        let c = DATE.captures(value)?;
        let month = c
            .get(3)
            .map_or(Some(0), |m| m.as_str().parse::<u8>().ok())?;
        let day = c
            .get(4)
            .map_or(Some(0), |m| m.as_str().parse::<u8>().ok())?;
        let year = c[2].parse::<i64>().ok()? * if c[1].is_empty() { 1 } else { -1 };
        (month <= 12 && day <= 31).then_some(Self { year, month, day })
    }

    fn label(self) -> String {
        let month = [
            "",
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ][self.month as usize];
        let year = self.year.abs();
        let era = if self.year < 0 { " BCE" } else { "" };
        if self.month == 0 {
            format!("{year}{era}")
        } else if self.day == 0 {
            format!("{month} {year}{era}")
        } else {
            format!("{month} {}, {year}{era}", self.day)
        }
    }
}

#[derive(Clone, Default)]
struct Entry {
    date: Option<Date>,
    display: String,
    label: String,
    description: String,
    category: String,
    unmarked: bool,
    references: usize,
}

fn key_for(date: &str, label: &str) -> String {
    NON_WORD
        .replace_all(&format!("{date}-{label}").to_lowercase(), "-")
        .chars()
        .take(60)
        .collect::<String>()
        .trim_matches('-')
        .into()
}

fn ordinal(n: i64) -> String {
    let suffix = if matches!(n % 100, 11..=13) {
        "th"
    } else {
        match n % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        }
    };
    format!("{n}{suffix}")
}

fn group_label(date: Date, width: i64) -> String {
    let bce = date.year < 0;
    let bucket = if bce {
        (-date.year - 1) / width
    } else {
        date.year / width
    };
    let era = if bce { " BCE" } else { "" };
    match width {
        100 => format!("{} Century{era}", ordinal(bucket + 1)),
        1000 => format!("{} Millennium{era}", ordinal(bucket + 1)),
        10 => format!("{}s{era}", bucket * width),
        1 => format!("{}{era}", bucket + i64::from(bce)),
        _ if bce => format!("{}–{} BCE", (bucket + 1) * width, bucket * width + 1),
        _ => format!("{}–{}", bucket * width, (bucket + 1) * width - 1),
    }
}

fn label(date: Date, level: i64) -> String {
    match level {
        -1 => Date { day: 0, ..date }.label(),
        -2 => date.label(),
        _ => group_label(date, level),
    }
}

fn render(entries: &[(String, Entry)], levels: &[i64], limit: usize, out: &mut Vec<String>) {
    if let Some((&level, remaining)) = levels.split_first() {
        let mut start = 0;
        while start < entries.len() {
            let group = label(entries[start].1.date.unwrap(), level);
            let end = start
                + entries[start..]
                    .iter()
                    .take_while(|(_, entry)| label(entry.date.unwrap(), level) == group)
                    .count();
            if end - start > limit && !remaining.is_empty() {
                render(&entries[start..end], remaining, limit, out);
            } else {
                out.push(format!("<h3 class=\"tl-group\">{group}</h3>"));
                render(&entries[start..end], &[], limit, out);
            }
            start = end;
        }
    } else {
        for (key, entry) in entries {
            let key = escape(key);
            let date = if entry.display.is_empty() {
                entry.date.unwrap().label()
            } else {
                entry.display.clone()
            };
            let category = if entry.category.is_empty() {
                String::new()
            } else {
                format!(" data-category=\"{}\"", escape(&entry.category))
            };
            let links: Vec<_> = (1..=entry.references)
                .map(|k| format!("<a class=\"tl-back\" href=\"#tlref-{key}-{k}\"></a>"))
                .collect();
            let back = if links.is_empty() {
                String::new()
            } else {
                format!(" ↩ {}", links.join(", "))
            };
            let description = if entry.description.is_empty() {
                String::new()
            } else {
                format!("\n\n{}", entry.description)
            };
            out.push(format!("<span class=\"tl-entry\" id=\"tl-{key}\"{category}></span>**{date}** — {}{back}{description}", entry.label));
        }
    }
}

pub(crate) fn prepare(
    prepared: &mut Prepared,
    input: &Input,
    meta: &Mapping,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let group = meta.get("timeline-group").filter(|v| !v.is_null());
    let spec = meta.get("timeline").filter(|value| match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(path) => !path.is_empty(),
        Value::Sequence(entries) => !entries.is_empty(),
        Value::Mapping(entries) => !entries.is_empty(),
        _ => true,
    });
    let placeholders = prepared.spans(&OPEN);
    if placeholders.len() > 1 {
        return Err("multiple timeline placeholders".into());
    }
    if spec.is_none() && group.is_none() && placeholders.is_empty() {
        return Ok(());
    }
    let definitions = match spec {
        Some(Value::String(path)) => source::yaml(&source::read(&input.asset_base.join(path))?)?,
        Some(Value::Mapping(map)) => map.clone(),
        Some(_) => {
            warnings.push("`timeline:` is neither a mapping nor a path to one".into());
            Mapping::new()
        }
        None => Mapping::new(),
    };
    let mut declared = BTreeMap::new();
    for (key, value) in &definitions {
        let key = scalar(key);
        let text = |name| value.get(name).map(scalar).unwrap_or_default();
        let label = text("label");
        if label.is_empty() {
            warnings.push(format!("timeline entry {key:?} has no label"));
            continue;
        }
        let date = value
            .get("date")
            .filter(|v| !v.is_null())
            .and_then(|date| Date::parse(&scalar(date)));
        if date.is_none() && value.get("date").is_some_and(|v| !v.is_null()) {
            warnings.push(format!("timeline entry {key:?} has an unrecognized date"));
            continue;
        }
        declared.insert(
            key,
            Entry {
                date,
                label,
                display: text("date-display"),
                category: text("category"),
                description: text("description"),
                unmarked: value
                    .get("unmarked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                references: 0,
            },
        );
    }
    let mut events = Vec::<(String, Entry)>::new();
    let mut edits = Vec::new();
    for (range, c) in prepared.spans(&MARKERS) {
        let content = if c[2].is_empty() {
            c[1].trim()
        } else {
            c[2].trim()
        };
        let (key, record, display) = if let Some(inline) = INLINE.captures(content) {
            let label = inline[4].trim();
            let explicit = inline.get(3).map(|m| m.as_str());
            let key = explicit.map_or_else(|| key_for(&inline[1], label), str::to_owned);
            let mut record = declared.get(&key).cloned().unwrap_or_default();
            if explicit.is_some() && !declared.contains_key(&key) {
                warnings.push(format!("timeline key {key:?} has no YAML entry"));
            }
            record.date = Date::parse(&inline[1]);
            record.label = label.into();
            record.display = inline.get(2).map_or("", |m| m.as_str()).into();
            (
                key,
                record,
                if c[2].is_empty() {
                    c[0].clone()
                } else {
                    label.into()
                },
            )
        } else if KEY.is_match(content) {
            let Some(entry) = declared.get(content) else {
                warnings.push(format!("timeline key {content:?} has no YAML entry"));
                continue;
            };
            (
                content.into(),
                entry.clone(),
                if c[2].is_empty() {
                    c[0].clone()
                } else {
                    content.into()
                },
            )
        } else {
            warnings.push(format!("malformed timeline marker {content:?}"));
            continue;
        };
        if record.date.is_none() {
            warnings.push(format!("timeline marker {key:?} has no valid date"));
            continue;
        }
        let index = events
            .iter()
            .position(|(existing, _)| *existing == key)
            .unwrap_or_else(|| {
                events.push((key.clone(), record));
                events.len() - 1
            });
        events[index].1.references += 1;
        let key = escape(&key);
        let n = events[index].1.references;
        edits.push((
            range,
            format!("<a class=\"tl-ref\" id=\"tlref-{key}-{n}\" href=\"#tl-{key}\">{display}</a>"),
        ));
    }
    prepared.edit(edits);
    for (key, entry) in declared {
        if entry.unmarked && !events.iter().any(|(existing, _)| *existing == key) {
            if entry.date.is_some() {
                events.push((key, entry));
            } else {
                warnings.push(format!("unmarked timeline entry {key:?} has no date"));
            }
        }
    }
    events.sort_by_key(|(_, entry)| entry.date);
    let grouping = group.map(scalar);
    let levels: Vec<i64> = match grouping.as_deref() {
        Some("auto") => vec![100, 10, 1, -1, -2],
        Some("century") => vec![100],
        Some("decade") => vec![10],
        Some("millennium") => vec![1000],
        Some(value) => value
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .map(|n| vec![n])
            .unwrap_or_else(|| {
                warnings.push(format!("invalid timeline-group {value:?}"));
                Vec::new()
            }),
        None => Vec::new(),
    };
    let limit = meta
        .get("timeline-group-max")
        .and_then(Value::as_u64)
        .unwrap_or(20) as usize;
    let mut items = Vec::new();
    render(&events, &levels, limit, &mut items);
    if !items.is_empty() {
        section(prepared, "timeline", &items.join("\n\n"));
    }
    Ok(())
}
