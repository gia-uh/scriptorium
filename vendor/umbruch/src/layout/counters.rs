//! Counters: the numbers of `counter-reset`, `counter-increment` and `counter-set`, and the text
//! that `counter()` and `counters()` make of them.
//!
//! https://www.w3.org/TR/css-lists-3/#auto-numbering

use crate::style::properties::computed::ComputedValues;
use crate::style::properties::generated::{CounterList, Quotes};
use crate::style::properties::specified::Display;
use std::collections::HashMap;
use std::rc::Rc;

/// One counter: its identity, which distinguishes counters that have the same name.
#[derive(Debug, Clone)]
struct Counter {
    id: usize,
    name: String,
    /// The parent of the element that created the counter. A `counter-reset` of a sibling
    /// replaces the counter, one of a child nests a new one inside of it.
    creator_parent: usize,
}

/// The counters in scope at the children of an element.
#[derive(Debug, Clone, Default)]
struct Frame {
    set: Rc<Vec<Counter>>,
    /// The counters of the last child that was left: they are in scope for the next sibling.
    last_child_set: Option<Rc<Vec<Counter>>>,
    /// The element or an ancestor has no box, so that counters do not change.
    inert: bool,
    /// An element with `display: contents`: its children are like children of its parent.
    contents: bool,
}

/// The state of the counters and quotation marks while the document is walked in tree order.
///
/// Call [`enter`](Self::enter) when an element is reached and [`leave`](Self::leave) after its
/// descendants.
/// https://www.w3.org/TR/css-lists-3/#counters-model
#[derive(Debug, Default)]
pub struct CounterState {
    frames: Vec<Frame>,
    values: HashMap<usize, i64>,
    next_id: usize,
    quote_depth: usize,
}

/// What the HTML specification adds to the style sheet of the user agent for lists
/// (https://html.spec.whatwg.org/multipage/rendering.html#lists): list items count in the
/// `list-item` counter, `<ol start>` and `<li value>` set it.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListHints {
    /// `<ol>`, `<ul>` and `<menu>`: they start a new `list-item` counter.
    pub resets_list_item: bool,
    /// The element generates a footnote in the paginated flow.
    pub footnote: bool,
    /// The number the list starts at, if `<ol start>` gives one.
    pub start: Option<i64>,
    /// The `value` of a `<li>`.
    pub value: Option<i64>,
}

impl CounterState {
    fn instantiate(&mut self, set: &mut Vec<Counter>, name: &str, value: i64, parent: usize) {
        // a counter of a sibling with the same name goes out of scope
        set.retain(|counter| !(counter.name == name && counter.creator_parent == parent));
        let id = self.next_id;
        self.next_id += 1;
        self.values.insert(id, value);
        set.push(Counter {
            id,
            name: name.to_owned(),
            creator_parent: parent,
        });
    }

    /// The counter of that name that is innermost, if any.
    fn innermost(set: &[Counter], name: &str) -> Option<usize> {
        set.iter()
            .rev()
            .find(|counter| counter.name == name)
            .map(|counter| counter.id)
    }

    /// Applies `counter-reset`, `counter-increment` and `counter-set` of an element (whose
    /// parent is `parent`) to the counters `set`.
    fn apply_properties(
        &mut self,
        set: &mut Vec<Counter>,
        parent: usize,
        style: &ComputedValues,
        hints: ListHints,
    ) {
        let mentions =
            |list: &CounterList, name: &str| list.0.iter().any(|(entry, _)| entry == name);
        let is_item = style.box_.display == Display::ListItem;

        // `counter-reset`; a list starts a new `list-item` counter at one before its first item
        let mut resets = style.generated.counter_reset.0.clone();
        if hints.resets_list_item && !mentions(&style.generated.counter_reset, "list-item") {
            resets.push((
                "list-item".to_owned(),
                Some(hints.start.map_or(0, |start| {
                    (start - 1).clamp(i32::MIN as i64, i32::MAX as i64) as i32
                })),
            ));
        }
        for (name, value) in &resets {
            self.instantiate(set, name, i64::from(value.unwrap_or(0)), parent);
        }

        // `counter-increment`; a list item counts in `list-item`
        let mut increments = style.generated.counter_increment.0.clone();
        if is_item && !mentions(&style.generated.counter_increment, "list-item") {
            increments.push(("list-item".to_owned(), Some(1)));
        }
        if hints.footnote && !mentions(&style.generated.counter_increment, "footnote") {
            increments.push(("footnote".to_owned(), Some(1)));
        }
        for (name, by) in &increments {
            let id = match Self::innermost(&set, name) {
                Some(id) => id,
                None => {
                    self.instantiate(set, name, 0, parent);
                    set.last().expect("the counter was just added").id
                }
            };
            // an increment that would leave the range of a 32 bit integer is not made
            let value = self.values.entry(id).or_insert(0);
            let step = i64::from(by.unwrap_or(1));
            if i32::try_from(*value + step).is_ok() {
                *value += step;
            }
        }

        // `counter-set`; `<li value>` sets the `list-item` counter
        let mut sets = style.generated.counter_set.0.clone();
        if let Some(value) = hints
            .value
            .filter(|_| is_item && !mentions(&style.generated.counter_set, "list-item"))
        {
            sets.push(("list-item".to_owned(), i32::try_from(value).ok()));
        }
        for (name, to) in &sets {
            let id = match Self::innermost(&set, name) {
                Some(id) => id,
                None => {
                    self.instantiate(set, name, 0, parent);
                    set.last().expect("the counter was just added").id
                }
            };
            self.values.insert(id, i64::from(to.unwrap_or(0)));
        }
    }

    /// Applies the counter properties of the `::marker` of the list item that was entered last
    /// to the counters of the item itself: the marker is not a scope of its own, so a counter
    /// that it resets stays in scope for the content that follows it.
    pub fn apply_to_current(&mut self, parent: usize, style: &ComputedValues) {
        let Some(frame) = self.frames.last() else {
            return;
        };
        if frame.inert {
            return;
        }
        let mut set = (*frame.set).clone();
        self.apply_properties(&mut set, parent, style, ListHints::default());
        if let Some(frame) = self.frames.last_mut() {
            frame.set = Rc::new(set);
        }
    }

    /// Counts for an element that is reached: the counters it inherits, then `counter-reset`,
    /// `counter-increment` and `counter-set`. `parent` identifies the parent element, `style`
    /// is the style of the element.
    pub fn enter(&mut self, parent: usize, style: &ComputedValues, hints: ListHints) {
        let parent_frame = self.frames.last().cloned().unwrap_or_default();
        if style.box_.display == Display::Contents && !parent_frame.inert {
            // an element without a box of its own does not set, reset or increment a counter,
            // but its children do
            let set = match &parent_frame.last_child_set {
                Some(sibling) => (**sibling).clone(),
                None => (*parent_frame.set).clone(),
            };
            self.frames.push(Frame {
                set: Rc::new(set),
                last_child_set: None,
                inert: false,
                contents: true,
            });
            return;
        }
        if parent_frame.inert || style.box_.display == Display::None {
            // an element without a box does not count, and neither do its descendants
            self.frames.push(Frame {
                inert: true,
                ..parent_frame
            });
            return;
        }
        let mut set: Vec<Counter> = (*parent_frame.set).clone();
        if let Some(sibling) = &parent_frame.last_child_set {
            for counter in sibling.iter() {
                // CSS Lists 3, "Inheriting counters": a counter of the previous sibling is only
                // inherited when no counter of that name is in scope from the parent
                if !set.iter().any(|existing| existing.name == counter.name) {
                    set.push(counter.clone());
                }
            }
        }

        if self.frames.is_empty() {
            self.instantiate(&mut set, "footnote", 0, parent);
        }
        self.apply_properties(&mut set, parent, style, hints);

        self.frames.push(Frame {
            set: Rc::new(set),
            last_child_set: None,
            inert: false,
            contents: false,
        });
    }

    /// Leaves the element that was entered last: its counters stay in scope for its following
    /// siblings.
    pub fn leave(&mut self) {
        let Some(frame) = self.frames.pop() else {
            return;
        };
        if frame.inert {
            return;
        }
        if let Some(parent) = self.frames.last_mut() {
            // (what follows an element without a box follows its last child)
            parent.last_child_set = Some(match frame.last_child_set {
                Some(last) if frame.contents => last,
                _ => frame.set,
            });
        }
    }

    /// The value of `counter(name)` for the element that was entered last. A name without a
    /// counter in scope counts as 0.
    pub fn value(&self, name: &str) -> i64 {
        self.frames
            .last()
            .and_then(|frame| Self::innermost(&frame.set, name))
            .and_then(|id| self.values.get(&id))
            .copied()
            .unwrap_or(0)
    }

    /// The counters in scope for the element that was entered last, with their values, outermost
    /// first (what `target-counter()` reads at the element that a link points at).
    pub fn snapshot(&self) -> HashMap<String, Vec<i64>> {
        let mut out: HashMap<String, Vec<i64>> = HashMap::new();
        let Some(frame) = self.frames.last() else {
            return out;
        };
        for counter in frame.set.iter() {
            out.entry(counter.name.clone())
                .or_default()
                .push(self.values.get(&counter.id).copied().unwrap_or(0));
        }
        out
    }

    /// The values of `counters(name, ...)`: the counters of that name in scope, outermost first.
    pub fn values(&self, name: &str) -> Vec<i64> {
        let Some(frame) = self.frames.last() else {
            return vec![0];
        };
        let values: Vec<i64> = frame
            .set
            .iter()
            .filter(|counter| counter.name == name)
            .map(|counter| self.values.get(&counter.id).copied().unwrap_or(0))
            .collect();
        if values.is_empty() { vec![0] } else { values }
    }

    /// The text of `open-quote` (with `mark`) or `no-open-quote` (without): the nesting of
    /// quotations gets one level deeper.
    pub fn open_quote(&mut self, quotes: &Quotes, lang: &str, mark: bool) -> String {
        let text = quotes
            .marks(self.quote_depth, lang)
            .map(|(open, _)| open)
            .filter(|_| mark);
        self.quote_depth += 1;
        text.unwrap_or_default()
    }

    /// The text of `close-quote` (with `mark`) or `no-close-quote`; the nesting gets one level
    /// shallower. Without an open quotation there is nothing to close and no mark.
    pub fn close_quote(&mut self, quotes: &Quotes, lang: &str, mark: bool) -> String {
        if self.quote_depth == 0 {
            return String::new();
        }
        self.quote_depth -= 1;
        quotes
            .marks(self.quote_depth, lang)
            .map(|(_, close)| close)
            .filter(|_| mark)
            .unwrap_or_default()
    }
}
