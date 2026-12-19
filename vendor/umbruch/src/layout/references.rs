//! Cross-references of generated content: `target-counter()`, `target-counters()` and
//! `target-text()` (CSS GCPM 3, "Cross-references").
//!
//! What they read is known only once the document is laid out: the counters and the text of the
//! target are those of a place that may come after the reference (a table of contents), and the
//! page it is on is known after pagination. So a document that uses them is laid out again with
//! what the previous layout found, until the page numbers stop changing
//! ([`layout_resolved`](super::layout_resolved)).

use std::collections::HashMap;

/// What is known of an element with an `id`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Target {
    /// The counters in scope at the element, by name, outermost first.
    pub counters: HashMap<String, Vec<i64>>,
    /// The text content of the element, without generated content and hidden elements.
    pub text: String,
    /// The value of the `page` counter on the page where the element starts, if it is known.
    pub page: Option<i64>,
}

/// The targets of a document by `id`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct References(pub HashMap<String, Target>);

impl References {
    /// The id that a link refers to: `#id`, or `document.html#id` (only the fragment is followed,
    /// since a link to another document cannot be resolved).
    pub fn fragment(url: &str) -> Option<&str> {
        let (before, fragment) = url.trim().split_once('#')?;
        before
            .is_empty()
            .then_some(fragment)
            .filter(|fragment| !fragment.is_empty())
    }

    /// The values of `target-counter()` and `target-counters()`: the counter `name` at the
    /// target, outermost first. `None` if there is no such target or counter.
    pub fn counter_values(&self, id: &str, name: &str) -> Option<Vec<i64>> {
        let target = self.0.get(id)?;
        if name == "page" {
            return target.page.map(|page| vec![page]);
        }
        // a name without a counter in scope counts as 0, as it does for `counter()`
        Some(
            target
                .counters
                .get(name)
                .cloned()
                .unwrap_or_else(|| vec![0]),
        )
    }

    pub fn text(&self, id: &str) -> Option<&str> {
        self.0.get(id).map(|target| target.text.as_str())
    }
}

/// What a reference in the `content` of a pseudo-element reads of its target.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    /// `target-counter()`: the innermost value of a counter.
    Counter(String, crate::style::counter_style::BoundStyle),
    /// `target-counters()`: the values of a counter, with a separator.
    Counters(String, String, crate::style::counter_style::BoundStyle),
    /// `target-text()`.
    Text,
}

impl References {
    /// The text that a reference to the target `id` (`None` if the link has none) puts into the
    /// `content`: nothing if the target or what it reads is not known.
    pub fn read(&self, id: Option<&str>, reading: &Reading) -> String {
        let Some(id) = id else { return String::new() };
        match reading {
            Reading::Counter(name, style) => self
                .counter_values(id, name)
                .and_then(|values| values.last().copied())
                .map(|value| style.format(value))
                .unwrap_or_default(),
            Reading::Counters(name, separator, style) => self
                .counter_values(id, name)
                .map(|values| {
                    let values: Vec<String> = values
                        .into_iter()
                        .map(|value| style.format(value))
                        .collect();
                    values.join(separator)
                })
                .unwrap_or_default(),
            Reading::Text => self.text(id).unwrap_or("").to_owned(),
        }
    }

    /// What the first layout of a document puts in the place of a reference, before anything is
    /// known of the targets: a number of two digits for a counter (what a page number of a table of
    /// contents mostly is), which the text is patched with the values for once they are known
    /// (see [`ReferenceRuns`]).
    pub fn placeholder(reading: &Reading) -> String {
        const GUESS: i64 = 10;
        match reading {
            Reading::Counter(_, style) | Reading::Counters(_, _, style) => style.format(GUESS),
            Reading::Text => String::new(),
        }
    }
}

/// A reference in the text of a text run: the bytes of the text that it is, and what it reads of
/// which target.
#[derive(Debug, Clone)]
pub struct ReferenceSpan {
    pub range: std::ops::Range<usize>,
    pub id: Option<String>,
    pub reading: Reading,
}

/// A text run of generated content with references in it, as the construction made it: its text
/// can be made again for other values of the targets.
#[derive(Debug, Clone)]
pub struct ReferenceRun {
    pub run: specs::Entity,
    /// The text node of the run in the DOM.
    pub node: crate::tree::DomRef,
    /// The text of the run, and the references in it.
    pub text: String,
    pub spans: Vec<ReferenceSpan>,
    /// How the white space of the text was processed: the `white-space` of the run, and whether
    /// the text followed white space.
    pub white_space: crate::style::properties::specified::WhiteSpace,
    pub after_white_space: bool,
}

impl ReferenceRun {
    /// The text of the run for the targets `references`.
    pub fn text_for(&self, references: &References) -> String {
        let mut text = String::with_capacity(self.text.len() + 8);
        let mut at = 0;
        for span in &self.spans {
            text.push_str(&self.text[at..span.range.start]);
            text.push_str(&references.read(span.id.as_deref(), &span.reading));
            at = span.range.end;
        }
        text.push_str(&self.text[at..]);
        text
    }
}

/// The text runs that references made, which the layout patches when it learns what the targets
/// are, instead of laying out the document again (`super::patch_references`). `patchable` is
/// false if a reference made text that cannot be patched: a run that is not there (its text was
/// empty), or one whose text was changed further (white space or `text-transform`), or the text of
/// a list marker or a footnote call.
#[derive(Debug, Default)]
pub struct ReferenceRuns {
    pub runs: Vec<ReferenceRun>,
    pub patchable: bool,
}
