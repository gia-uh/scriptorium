//! This module provides CSS declaration parsing using the `cssparser` and `selectors` crates.

use super::counter_style::{self, CounterStyleRef, CounterStyles};
use super::font_face::{FontFaceRule, parse_font_face};
use super::media::MediaEnv;
use super::properties::custom::{self, CustomProperties};
use super::properties::specified::{
    CssWideDeclaration, CustomDeclaration, Font, ParseDeclaration, PropertyDeclaration,
    UnparsedDeclaration,
};
use crate::layout::text::font::FontContext;
use crate::tree::ElementRef;

use cssparser::{
    AtRuleParser, BasicParseErrorKind, CowRcStr, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, ToCss, Token,
};
use html5ever::{LocalName, Namespace};
use log::warn;
use precomputed_hash::PrecomputedHash;
use selectors::context::{MatchingForInvalidation, NeedsSelectorFlags, QuirksMode, SelectorCaches};
use selectors::matching;
use selectors::parser::{
    NonTSPseudoClass, ParseRelative, SelectorImpl, SelectorList, SelectorParseErrorKind,
};
use std::path::Path;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum StyleParseError {
    #[error("unknown property {name}")]
    UnknownProperty { name: String },
    /// A property that is not implemented, and the issue that tracks it.
    #[error("{name} is not supported yet (https://github.com/manuel-rhdt/umbruch/issues/{issue})")]
    Unsupported { name: String, issue: u32 },
    #[error("unsupported value")]
    InvalidValue,
    #[error("selector parser error {0:?}")]
    SelectorParserError(SelectorParseErrorKind),
}

/// What went wrong in a declaration, for the log: the message of the error of the style sheet
/// (for a property that is not supported, with the issue that tracks it), else the error as is.
fn describe_error(error: &ParseError<StyleParseError>) -> String {
    match &error.kind {
        cssparser::ParseErrorKind::Custom(custom) => custom.to_string(),
        other => format!("{other:?}"),
    }
}

/// Whether this is the first time that the unsupported property is reported in the process.
fn first_report(property: &str) -> bool {
    static REPORTED: std::sync::Mutex<Option<std::collections::HashSet<String>>> =
        std::sync::Mutex::new(None);
    let mut reported = REPORTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reported
        .get_or_insert_with(Default::default)
        .insert(property.to_ascii_lowercase())
}

/// Logs a declaration that could not be parsed. A property that is not supported (see
/// `#[unsupported]`) is reported once for the process, however many declarations of it there are:
/// the message is the same for all of them.
fn warn_declaration(text: &str, error: &ParseError<StyleParseError>) {
    if let cssparser::ParseErrorKind::Custom(StyleParseError::Unsupported { name, .. }) =
        &error.kind
    {
        if first_report(name) {
            warn!("{}", describe_error(error));
        }
        return;
    }
    warn!(
        "Error while parsing declaration {:?}: {}",
        text,
        describe_error(error)
    )
}

impl From<SelectorParseErrorKind> for StyleParseError {
    fn from(err: SelectorParseErrorKind) -> Self {
        StyleParseError::SelectorParserError(err)
    }
}

#[derive(Debug)]
pub struct Styles {
    rules: Vec<QualifiedRule>,
    /// The number of rules at the start of `rules` that come from the user agent style sheet.
    user_agent_rules: usize,
    /// What the media queries of the style sheets are evaluated against.
    media: MediaEnv,
    /// The `@font-face` rules of the document, in order.
    font_faces: Vec<FontFaceRule>,
    /// The fonts of the document, made from `font_faces` when they are first needed.
    fonts: std::sync::OnceLock<std::sync::Arc<FontContext>>,
    /// The `@counter-style` rules of the document, in order.
    counter_style_rules: counter_style::CounterStyleRules,
    /// The counter styles of the document, made from the rules when they are first needed.
    counter_styles: std::sync::OnceLock<std::sync::Arc<CounterStyles>>,
    /// The selectors of `rules` by what an element must have to match them, made when rules
    /// are first matched after the style sheets changed.
    index: std::sync::OnceLock<RuleIndices>,
}

impl Default for Styles {
    fn default() -> Self {
        let ua_style = include_str!("../../resources/user-agent.css");
        let mut styles = Styles::empty();
        crate::engine::without_warnings(|| styles.parse_stylesheet(ua_style, Path::new("."), true));
        styles.user_agent_rules = styles.rules.len();
        styles
    }
}

impl Styles {
    /// Style sheets without any rule, not even the ones of the user agent. Cheap, unlike
    /// `default()`, which parses the user agent style sheet.
    pub fn empty() -> Self {
        Styles {
            rules: vec![],
            user_agent_rules: 0,
            media: MediaEnv::default(),
            font_faces: vec![],
            fonts: Default::default(),
            counter_style_rules: Default::default(),
            counter_styles: Default::default(),
            index: Default::default(),
        }
    }

    /// The fonts of the document: the installed and built-in ones and the faces of its
    /// `@font-face` rules. The faces are loaded the first time this is called after the style
    /// sheets changed.
    pub fn font_context(&self) -> std::sync::Arc<FontContext> {
        self.fonts
            .get_or_init(|| FontContext::new(&self.font_faces))
            .clone()
    }

    /// The counter styles of the document: the predefined ones and the ones of its
    /// `@counter-style` rules.
    pub fn counter_styles(&self) -> std::sync::Arc<CounterStyles> {
        self.counter_styles
            .get_or_init(|| std::sync::Arc::new(CounterStyles::new(&self.counter_style_rules)))
            .clone()
    }

    /// Sets the page that the media queries of the style sheets read from now on are evaluated
    /// against.
    pub fn set_media(&mut self, media: MediaEnv) {
        self.media = media;
    }

    /// Whether the media queries of a `media` attribute match (no queries match everything).
    pub fn media_matches(&self, queries: &str) -> bool {
        super::media::matches_text(queries, &self.media)
    }

    /// Reads a style sheet whose relative URLs (`@font-face` sources) are relative to the
    /// current directory.
    pub fn parse_css(&mut self, input: &str) {
        self.parse_css_in(input, Path::new("."))
    }

    /// Reads a style sheet whose relative URLs are relative to `base_dir`.
    pub fn parse_css_in(&mut self, input: &str, base_dir: &Path) {
        self.parse_stylesheet(input, base_dir, false);
    }

    fn parse_stylesheet(&mut self, input: &str, base_dir: &Path, user_agent: bool) {
        // The content of a `<style>` of an XHTML document may be wrapped in a CDATA section,
        // which the HTML parser keeps as text.
        let unwrapped;
        let input = if input.contains("<![CDATA[") {
            unwrapped = input.replace("<![CDATA[", "").replace("]]>", "");
            &unwrapped
        } else {
            input
        };
        let mut parser = Parser::new(input);
        let mut top_level = TopLevelParser {
            media: self.media,
            base_dir: base_dir.to_path_buf(),
            selector_parser: SelectorParser { user_agent },
        };
        self.fonts.take();
        self.counter_styles.take();
        self.index.take();

        for rule in StyleSheetParser::new(&mut parser, &mut top_level) {
            match rule {
                Err((error, text, _location)) => {
                    warn!("Could not parse CSS rule {:?}: {:?}", text, error)
                }
                Ok(rules) => {
                    for rule in rules {
                        match rule {
                            TopLevelRule::Style(rule) => self.rules.push(rule),
                            TopLevelRule::FontFace(rule) => self.font_faces.push(rule),
                            TopLevelRule::CounterStyle(name, rule) => {
                                self.counter_style_rules.0.push((name, rule))
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn add_stylesheet(&mut self, href: &str, base_dir: &Path) {
        if href.starts_with("//")
            || href.starts_with("http://")
            || href.starts_with("https://")
            || href.starts_with("data:")
        {
            warn!("Skipping non-local stylesheet \"{}\"", href);
            return;
        }

        // (the style sheet is a file of the document like any other: see `resource`)
        match crate::resource::read_file(href, base_dir, base_dir) {
            Ok((bytes, path)) => match String::from_utf8(bytes) {
                // relative URLs in the style sheet are relative to the style sheet
                Ok(css) => {
                    let sheet_dir = path.parent().unwrap_or(base_dir);
                    crate::style::url_context::with(sheet_dir, base_dir, || {
                        self.parse_css_in(&css, sheet_dir)
                    })
                }
                Err(_) => warn!("Could not read stylesheet \"{}\": it is not UTF-8", href),
            },
            Err(error) => warn!("Could not read stylesheet \"{}\": {}", href, error),
        }
    }

    /// Whether the rule at `index` of `rules_iter` comes from the user agent style sheet.
    pub fn is_user_agent_rule(&self, index: usize) -> bool {
        index < self.user_agent_rules
    }

    /// Removes the rules of the document, to read its style sheets again.
    pub fn clear_author_rules(&mut self) {
        self.rules.truncate(self.user_agent_rules);
        self.font_faces.clear();
        self.counter_style_rules.0.clear();
        self.counter_styles.take();
        self.fonts.take();
        self.index.take();
    }

    pub fn rules_iter(&self) -> impl DoubleEndedIterator<Item = &QualifiedRule> {
        self.rules.iter()
    }

    /// The rule at `index` of `rules_iter`.
    pub fn rule(&self, index: usize) -> &QualifiedRule {
        &self.rules[index]
    }

    /// The rules that match `element`, or its pseudo-element `pseudo`, as their index in
    /// `rules_iter` (in source order) and the specificity of their most specific selector that
    /// matches. Only the selectors filed under the ID, the classes and the name of the element
    /// (see [`RuleIndex`]) are tried.
    pub fn matching_rules(
        &self,
        element: &ElementRef,
        pseudo: Option<PseudoElement>,
    ) -> Vec<(usize, u32)> {
        let indices = self.index.get_or_init(|| RuleIndices::new(&self.rules));
        let index = if pseudo.is_some() {
            &indices.pseudo_elements
        } else {
            &indices.elements
        };
        let mut candidates = Vec::new();
        index.candidates(element, &mut candidates);
        // (a selector can be found twice, for an element with a class twice)
        candidates.sort_unstable();
        candidates.dedup();

        let mut caches = SelectorCaches::default();
        let mut context = matching::MatchingContext::new(
            if pseudo.is_some() {
                matching::MatchingMode::ForStatelessPseudoElement
            } else {
                matching::MatchingMode::Normal
            },
            None,
            &mut caches,
            QuirksMode::NoQuirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        let mut matched: Vec<(usize, u32)> = Vec::new();
        for (rule, selector) in candidates {
            let GeneralizedSelector::Selectors(list) = &self.rules[rule as usize].selectors else {
                continue;
            };
            let selector = &list.slice()[selector as usize];
            // (a selector with other pseudo-elements, `::before::marker`, is not for the one)
            if let Some(pseudo) = &pseudo {
                if !selector
                    .pseudo_elements()
                    .iter()
                    .copied()
                    .eq(std::slice::from_ref(pseudo).iter())
                {
                    continue;
                }
            }
            if !matching::matches_selector(selector, 0, None, element, &mut context) {
                continue;
            }
            let specificity = selector.specificity();
            match matched.last_mut() {
                Some((last, max)) if *last == rule as usize => *max = (*max).max(specificity),
                _ => matched.push((rule as usize, specificity)),
            }
        }
        matched
    }

    /// The rules of the document, without the ones of the user agent style sheet.
    pub fn author_rules_iter(&self) -> impl DoubleEndedIterator<Item = &QualifiedRule> {
        self.rules[self.user_agent_rules.min(self.rules.len())..].iter()
    }
}

/// The selectors of the element rules and of the pseudo-element rules, indexed apart.
#[derive(Debug)]
struct RuleIndices {
    elements: RuleIndex,
    pseudo_elements: RuleIndex,
}

impl RuleIndices {
    fn new(rules: &[QualifiedRule]) -> Self {
        let mut indices = RuleIndices {
            elements: RuleIndex::default(),
            pseudo_elements: RuleIndex::default(),
        };
        for (rule_index, rule) in rules.iter().enumerate() {
            let GeneralizedSelector::Selectors(list) = &rule.selectors else {
                continue;
            };
            for (selector_index, selector) in list.slice().iter().enumerate() {
                let index = if selector.has_pseudo_element() {
                    &mut indices.pseudo_elements
                } else {
                    &mut indices.elements
                };
                index.insert(selector, (rule_index as u32, selector_index as u32));
            }
        }
        indices
    }
}

/// The selectors of the rules, each filed under what an element must have to match it, as
/// browsers do: the ID, a class or the name in its rightmost compound selector (the one of the
/// originating element for a pseudo-element), in this order of preference. An element only
/// tries the selectors filed under its ID, its classes and its name, and the ones that need none
/// of them. A selector is the index of its rule and its index in the selector list of the rule.
#[derive(Debug, Default)]
struct RuleIndex {
    by_id: rustc_hash::FxHashMap<Box<str>, Vec<(u32, u32)>>,
    by_class: rustc_hash::FxHashMap<Box<str>, Vec<(u32, u32)>>,
    /// By the name in lowercase: the name of an element outside of HTML is matched as it is
    /// written, so an element looks up its name in lowercase as well.
    by_name: rustc_hash::FxHashMap<Box<str>, Vec<(u32, u32)>>,
    other: Vec<(u32, u32)>,
}

impl RuleIndex {
    fn insert(&mut self, selector: &selectors::parser::Selector<Selectors>, entry: (u32, u32)) {
        use selectors::parser::{Combinator, Component};
        enum Key<'a> {
            Id(&'a str),
            Class(&'a str),
            Name(&'a str),
            Other,
        }
        let mut key = Key::Other;
        let mut iter = selector.iter();
        loop {
            for component in iter.by_ref() {
                match component {
                    Component::ID(id) => key = Key::Id(&id.0),
                    Component::Class(class) if !matches!(key, Key::Id(_)) => {
                        key = Key::Class(&class.0)
                    }
                    Component::LocalName(name) if matches!(key, Key::Other) => {
                        key = Key::Name(&name.lower_name.0)
                    }
                    _ => {}
                }
            }
            // (the rightmost compound of `p::before` is the pseudo-element; the one of the element
            // is the next)
            match iter.next_sequence() {
                Some(Combinator::PseudoElement) => continue,
                _ => break,
            }
        }
        match key {
            Key::Id(id) => self.by_id.entry(id.into()).or_default().push(entry),
            Key::Class(class) => self.by_class.entry(class.into()).or_default().push(entry),
            Key::Name(name) => self.by_name.entry(name.into()).or_default().push(entry),
            Key::Other => self.other.push(entry),
        }
    }

    /// Adds the selectors that `element` may match to `out`.
    fn candidates(&self, element: &ElementRef, out: &mut Vec<(u32, u32)>) {
        use html5ever::{QualName, local_name, ns};
        out.extend_from_slice(&self.other);
        let name = &*element.name.local;
        let lowercase;
        let name = if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            lowercase = name.to_ascii_lowercase();
            &lowercase
        } else {
            name
        };
        if let Some(entries) = self.by_name.get(name) {
            out.extend_from_slice(entries);
        }
        let attributes = element.attributes.borrow();
        if !self.by_id.is_empty() {
            if let Some(id) = attributes.get(&QualName::new(None, ns!(), local_name!("id"))) {
                if let Some(entries) = self.by_id.get(&*id.value) {
                    out.extend_from_slice(entries);
                }
            }
        }
        if !self.by_class.is_empty() {
            if let Some(classes) = attributes.get(&QualName::new(None, ns!(), local_name!("class")))
            {
                for class in classes.value.split(selectors::attr::SELECTOR_WHITESPACE) {
                    if let Some(entries) = self.by_class.get(class) {
                        out.extend_from_slice(entries);
                    }
                }
            }
        }
    }
}

#[derive(Debug)]
pub enum GeneralizedSelector {
    AtPage(PageSelector),
    Selectors(SelectorList<Selectors>),
}

/// The pseudo-class of an `@page` selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PagePseudo {
    First,
    Left,
    Right,
    /// `:blank`: a page that a forced break to a left or right page left empty.
    Blank,
    /// `:nth(An+B)`, `:nth(An+B of name)`: CSS GCPM 3, 3.1.
    Nth(PageNth),
}

/// The argument of `:nth()` of an `@page` selector: the pages whose number (counted from 1) is
/// `a * n + b` for some `n >= 0`, in the document or, with a name, in the page groups with that
/// name (the pages that an element with that `page` and a forced break creates).
/// https://www.w3.org/TR/css-gcpm-3/#document-page-selectors
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageNth {
    pub a: i32,
    pub b: i32,
    pub of: Option<std::sync::Arc<str>>,
}

impl PageNth {
    /// Whether the page with the number `position` (counted from 1) is one of the pages.
    pub fn matches(&self, position: usize) -> bool {
        let position = position as i64;
        let (a, b) = (i64::from(self.a), i64::from(self.b));
        if a == 0 {
            return position == b;
        }
        let distance = position - b;
        distance % a == 0 && distance / a >= 0
    }

    /// Whether it selects exactly the first page of a group: the one case that the size and
    /// the margins of a page can follow (see `layout::pages`).
    pub fn is_first_of_group(&self) -> bool {
        self.of.is_some() && self.a == 0 && self.b == 1
    }
}

/// The selector of an `@page` rule: an optional page name (see the `page` property) and an
/// optional pseudo-class.
/// https://www.w3.org/TR/css-page-3/#page-selectors
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageSelector {
    pub name: Option<std::sync::Arc<str>>,
    pub pseudo: Option<PagePseudo>,
}

impl PageSelector {
    /// The selector of a plain `@page` rule.
    pub fn any() -> Self {
        Self::default()
    }

    pub fn pseudo(pseudo: PagePseudo) -> Self {
        PageSelector {
            name: None,
            pseudo: Some(pseudo),
        }
    }

    /// The specificity: the page name counts most, then `:first`, then `:left` and `:right`.
    /// https://www.w3.org/TR/css-page-3/#cascading-and-page-context
    pub fn specificity(&self) -> u32 {
        let name = if self.name.is_some() { 100 } else { 0 };
        let pseudo = match self.pseudo {
            None => 0,
            Some(PagePseudo::First | PagePseudo::Blank | PagePseudo::Nth(_)) => 10,
            Some(PagePseudo::Left | PagePseudo::Right) => 1,
        };
        name + pseudo
    }
}

/// The margin boxes that can hold headers and footers.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum MarginBoxKind {
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
    TopLeftCorner,
    TopRightCorner,
    BottomLeftCorner,
    BottomRightCorner,
}

impl MarginBoxKind {
    pub const ALL: [MarginBoxKind; 10] = [
        MarginBoxKind::TopLeft,
        MarginBoxKind::TopCenter,
        MarginBoxKind::TopRight,
        MarginBoxKind::BottomLeft,
        MarginBoxKind::BottomCenter,
        MarginBoxKind::BottomRight,
        MarginBoxKind::TopLeftCorner,
        MarginBoxKind::TopRightCorner,
        MarginBoxKind::BottomLeftCorner,
        MarginBoxKind::BottomRightCorner,
    ];

    fn from_name(name: &str) -> Option<Self> {
        Some(match_ignore_ascii_case! { name,
            "top-left" => MarginBoxKind::TopLeft,
            "top-center" => MarginBoxKind::TopCenter,
            "top-right" => MarginBoxKind::TopRight,
            "bottom-left" => MarginBoxKind::BottomLeft,
            "bottom-center" => MarginBoxKind::BottomCenter,
            "bottom-right" => MarginBoxKind::BottomRight,
            "top-left-corner" => MarginBoxKind::TopLeftCorner,
            "top-right-corner" => MarginBoxKind::TopRightCorner,
            "bottom-left-corner" => MarginBoxKind::BottomLeftCorner,
            "bottom-right-corner" => MarginBoxKind::BottomRightCorner,
            _ => return None,
        })
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum CounterName {
    Page,
    Pages,
}

/// One component of the value of the `content` property of a margin box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentItem {
    String(String),
    Counter(CounterName, CounterStyleRef),
    /// `string(name, which)`: a string that `string-set` has set (CSS GCPM 3).
    NamedString(String, StringSelector),
}

/// Which value of a named string `string()` takes on a page.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum StringSelector {
    /// The first value that is set on the page, or else the value that the page starts with.
    #[default]
    First,
    /// Taken as `first`: the exact value at the start of the page is not told apart.
    Start,
    /// The last value that is set on the page, or else the value that the page starts with.
    Last,
    /// Empty on a page that sets the string, the value that the page starts with otherwise.
    FirstExcept,
}

/// The value of `-umbruch-page-label`, the label of the page in the PDF (what the page box of a
/// viewer shows). There is no CSS property for this.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PageLabelSpec {
    /// The label is the number that the footer or else the header of the page prints.
    #[default]
    Auto,
    /// The label is the number of the page in decimal digits.
    None,
    /// A prefix and the number in a style, written like `content`: `"A-" counter(page, upper-roman)`.
    /// The text after `counter(page)` is not part of the label, and no other counter can come
    /// before it.
    Content(Vec<ContentItem>),
}

/// A margin at-rule such as `@bottom-center { content: counter(page) }` inside of `@page`.
#[derive(Debug)]
pub struct MarginBoxRule {
    pub kind: MarginBoxKind,
    pub properties: PropertyDeclarationBlock,
    pub content: Option<Vec<ContentItem>>,
}

#[derive(Debug)]
pub struct QualifiedRule {
    selectors: GeneralizedSelector,
    pub properties: PropertyDeclarationBlock,
    pub margin_boxes: Vec<MarginBoxRule>,
    pub footnote_area: Vec<PropertyDeclarationBlock>,
    /// `-umbruch-page-label` of an `@page` rule.
    pub page_label: Option<PageLabelSpec>,
}

impl QualifiedRule {
    pub fn new(selectors: SelectorList<Selectors>, properties: PropertyDeclarationBlock) -> Self {
        QualifiedRule {
            selectors: GeneralizedSelector::Selectors(selectors),
            properties,
            margin_boxes: vec![],
            footnote_area: vec![],
            page_label: None,
        }
    }

    pub fn matches(&self, elem: &ElementRef) -> bool {
        self.matching_specificity(elem).is_some()
    }

    /// The specificity of the most specific selector of this rule that matches `elem`, or `None`
    /// if the rule does not match. Used to order the cascade: rules with higher specificity are
    /// applied later and win over earlier declarations of the same property.
    pub fn matching_specificity(&self, elem: &ElementRef) -> Option<u32> {
        self.matching_specificity_of(elem, &[])
    }

    /// Like [`matching_specificity`](Self::matching_specificity) for the pseudo-element `pseudo`
    /// of `elem`: only the selectors that end in that pseudo-element are tried, and they are
    /// matched against the originating element `elem`.
    pub fn matching_pseudo_specificity(
        &self,
        elem: &ElementRef,
        pseudo: PseudoElement,
    ) -> Option<u32> {
        self.matching_specificity_of(elem, &[pseudo])
    }

    /// Like [`matching_pseudo_specificity`](Self::matching_pseudo_specificity) for a pseudo-element
    /// of a pseudo-element: the `::marker` of the `::before` of `elem`, for `outer` `Before` and
    /// `inner` `Marker`.
    pub fn matching_nested_pseudo_specificity(
        &self,
        elem: &ElementRef,
        outer: PseudoElement,
        inner: PseudoElement,
    ) -> Option<u32> {
        // (the pseudo-elements of a selector are listed from the right)
        self.matching_specificity_of(elem, &[inner, outer])
    }

    /// The specificity for the pseudo-elements `pseudos` (the rightmost first), none for the
    /// element itself.
    fn matching_specificity_of(&self, elem: &ElementRef, pseudos: &[PseudoElement]) -> Option<u32> {
        let GeneralizedSelector::Selectors(list) = &self.selectors else {
            return None;
        };
        let mut caches = SelectorCaches::default();
        let mut context = matching::MatchingContext::new(
            if !pseudos.is_empty() {
                matching::MatchingMode::ForStatelessPseudoElement
            } else {
                matching::MatchingMode::Normal
            },
            None,
            &mut caches,
            QuirksMode::NoQuirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        list.slice()
            .iter()
            // (a selector with other pseudo-elements, `::before::marker`, is not for the one)
            .filter(|selector| {
                pseudos.is_empty()
                    || selector
                        .pseudo_elements()
                        .iter()
                        .copied()
                        .eq(pseudos.iter())
            })
            .filter(|selector| matching::matches_selector(selector, 0, None, elem, &mut context))
            .map(|selector| selector.specificity())
            .max()
    }

    pub fn is_page_declaration(&self) -> bool {
        self.page_selector().is_some()
    }

    /// The page pseudo-class if this is an `@page` rule.
    pub fn page_selector(&self) -> Option<&PageSelector> {
        match &self.selectors {
            GeneralizedSelector::AtPage(selector) => Some(selector),
            _ => None,
        }
    }
}

/// A declaration as it is written: the name of the property and the text of its value. Every
/// declaration is kept, also those of properties that are not known, for the CSS of the SVG
/// elements, which Umbruch does not interpret itself.
#[derive(Debug, Clone, PartialEq)]
pub struct RawDeclaration {
    pub name: String,
    /// The text of the value, without a trailing `!important`.
    pub value: String,
    pub important: bool,
}

/// A declaration and whether it is `!important`.
#[derive(Debug)]
pub struct ParsedDeclaration {
    declaration: PropertyDeclaration<'static>,
    important: bool,
}

#[derive(Debug, Default)]
pub struct PropertyDeclarationBlock {
    declarations: Vec<ParsedDeclaration>,
    raw: Vec<RawDeclaration>,
}

impl PropertyDeclarationBlock {
    pub fn new() -> Self {
        Default::default()
    }

    /// Parses the value of a `style` attribute (a declaration list without surrounding braces).
    pub fn parse_inline(input: &str) -> Self {
        let mut parser = Parser::new(input);
        Self::parse_declarations(&mut parser)
    }

    /// Parses a declaration list up to the end of the input.
    fn parse_declarations(input: &mut Parser) -> Self {
        let mut body_parser = StyleBodyParser {
            raw: vec![],
            nesting: None,
        };
        let mut block = Self::new();
        for item in RuleBodyParser::new(input, &mut body_parser) {
            match item {
                Ok(BodyItem::Declaration(declaration)) => block.declarations.push(declaration),
                // there are no nested rules without `nesting`
                Ok(BodyItem::Rules { .. }) => {}
                Err((error, text, _location)) => {
                    // the properties of SVG elements are for the SVG parser
                    if !is_svg_property(text) {
                        warn_declaration(text, &error)
                    }
                }
            }
        }
        block.raw = body_parser.raw;
        block
    }

    fn is_empty(&self) -> bool {
        self.declarations.is_empty() && self.raw.is_empty()
    }

    /// The declarations as they are written.
    pub fn raw_declarations(&self) -> &[RawDeclaration] {
        &self.raw
    }

    /// The declarations that are not `!important`, in the order to apply them: `font-size`
    /// first, so that the lengths in `em` of the other declarations are relative to it.
    pub fn normal_declarations(&self) -> impl Iterator<Item = &PropertyDeclaration<'_>> {
        self.ordered(false)
    }

    /// The `!important` declarations, in the order to apply them.
    pub fn important_declarations(&self) -> impl Iterator<Item = &PropertyDeclaration<'_>> {
        self.ordered(true)
    }

    /// All declarations in the order to apply them: the ones that are not `!important`, then the
    /// ones that are, so that the latter win within the block. The cascade of several rules
    /// applies the two kinds in separate passes.
    pub fn declarations(&self) -> impl Iterator<Item = &PropertyDeclaration<'_>> {
        self.normal_declarations()
            .chain(self.important_declarations())
    }

    pub fn has_important(&self) -> bool {
        self.declarations
            .iter()
            .any(|declaration| declaration.important)
    }

    fn ordered(&self, important: bool) -> impl Iterator<Item = &PropertyDeclaration<'_>> {
        let is_font_size = |decl: &PropertyDeclaration| {
            matches!(decl, PropertyDeclaration::Font(Font::FontSize(_)))
        };
        let of_kind = move |parsed: &&ParsedDeclaration| parsed.important == important;
        let first = self
            .declarations
            .iter()
            .filter(of_kind)
            .filter(move |parsed| is_font_size(&parsed.declaration));
        let rest = self
            .declarations
            .iter()
            .filter(of_kind)
            .filter(move |parsed| !is_font_size(&parsed.declaration));
        first.chain(rest).map(|parsed| &parsed.declaration)
    }
}

/// Reads the rules of a style sheet: a rule of a `@media` block gives its rules, if the queries
/// match, so every rule is a list.
#[derive(Debug, Default)]
struct TopLevelParser {
    media: MediaEnv,
    selector_parser: SelectorParser,
    /// The directory of the style sheet, for the URLs in it.
    base_dir: std::path::PathBuf,
}

/// A rule of the top level of a style sheet, or in a `@media` block.
enum TopLevelRule {
    Style(QualifiedRule),
    FontFace(FontFaceRule),
    CounterStyle(std::sync::Arc<str>, counter_style::Descriptors),
}

impl<'i> QualifiedRuleParser<'i> for TopLevelParser {
    /// The selectors and their text, for the rules nested in the rule.
    type Prelude = (SelectorList<Selectors>, String);
    type QualifiedRule = Vec<TopLevelRule>;
    type Error = StyleParseError;

    fn parse_prelude<'t>(
        &mut self,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<Self::Error>> {
        let start = input.position();
        let selector_list = SelectorList::parse(&self.selector_parser, input, ParseRelative::No)
            .map_err(|err| err.into::<StyleParseError>())?;
        Ok((selector_list, input.slice_from(start).trim().to_owned()))
    }

    fn parse_block<'t>(
        &mut self,
        (selectors, text): Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::QualifiedRule, ParseError<Self::Error>> {
        Ok(parse_style_block(
            selectors,
            &text,
            input,
            self.media,
            &self.base_dir,
            self.selector_parser,
        ))
    }
}

/// What follows the name of an at-rule of the top level.
enum AtPrelude {
    Page(Vec<PageSelector>),
    /// Whether the media queries match.
    Media(bool),
    FontFace,
    CounterStyle(std::sync::Arc<str>),
}

/// `<page-selector>`: an optional page name, and an optional pseudo-class. What follows it (a
/// comma, or the end) is for the caller.
fn parse_page_selector<'i>(
    input: &mut Parser<'i>,
) -> Result<PageSelector, ParseError<StyleParseError>> {
    let invalid = || ParseError {
        kind: cssparser::ParseErrorKind::Custom(StyleParseError::InvalidValue),
    };
    let name = input
        .try_parse(|input| input.expect_ident().map(|ident| ident.clone()))
        .ok()
        .map(|ident| std::sync::Arc::<str>::from(&*ident));
    if input.try_parse(|input| input.expect_colon()).is_err() {
        return Ok(PageSelector { name, pseudo: None });
    }
    let token = input.next()?.clone();
    let pseudo = match token {
        Token::Ident(ident) => match_ignore_ascii_case! { &ident,
            "first" => PagePseudo::First,
            "left" => PagePseudo::Left,
            "right" => PagePseudo::Right,
            "blank" => PagePseudo::Blank,
            _ => return Err(invalid()),
        },
        Token::Function(function) if function.eq_ignore_ascii_case("nth") => input
            .parse_nested_block(|input| {
                let (a, b) = cssparser::parse_nth(input)?;
                let of = if input.is_exhausted() {
                    None
                } else {
                    input.expect_ident_matching("of")?;
                    let group = input.expect_ident()?.clone();
                    input.expect_exhausted()?;
                    Some(std::sync::Arc::<str>::from(&*group))
                };
                Ok(PagePseudo::Nth(PageNth { a, b, of }))
            })?,
        _ => return Err(invalid()),
    };
    Ok(PageSelector {
        name,
        pseudo: Some(pseudo),
    })
}

impl<'i> AtRuleParser<'i> for TopLevelParser {
    type Prelude = AtPrelude;
    type AtRule = Vec<TopLevelRule>;
    type Error = StyleParseError;

    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<Self::Error>> {
        if name.eq_ignore_ascii_case("media") {
            let matches = super::media::matches(input, &self.media);
            // what is left of an invalid query is skipped with the rule
            while input.next().is_ok() {}
            return Ok(AtPrelude::Media(matches));
        }
        if name.eq_ignore_ascii_case("font-face") {
            return Ok(AtPrelude::FontFace);
        }
        if name.eq_ignore_ascii_case("counter-style") {
            return counter_style::parse_rule_name(input).map(AtPrelude::CounterStyle);
        }
        if !name.eq_ignore_ascii_case("page") {
            return Err(ParseError::from_basic_kind(
                BasicParseErrorKind::AtRuleInvalid,
            ));
        }
        let mut selectors = vec![];
        loop {
            selectors.push(parse_page_selector(input)?);
            if input.is_exhausted() {
                break;
            }
            input.expect_comma()?;
            // (the `@page` that some style sheets repeat in a list, `@page a, @page b`, is not
            // valid CSS, but is meant to be read as a list)
            let _ = input.try_parse(|input| match input.next()? {
                Token::AtKeyword(keyword) if keyword.eq_ignore_ascii_case("page") => Ok(()),
                _ => Err(ParseError {
                    kind: cssparser::ParseErrorKind::Custom(StyleParseError::InvalidValue),
                }),
            });
        }
        Ok(AtPrelude::Page(selectors))
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::AtRule, ParseError<Self::Error>> {
        let prelude = match prelude {
            AtPrelude::Page(prelude) => prelude,
            AtPrelude::Media(matches) => {
                // the rules of the block, nested blocks included
                let mut rules = vec![];
                for rule in StyleSheetParser::new(input, self) {
                    match rule {
                        Err((error, text, _location)) => {
                            warn!("Could not parse CSS rule {:?}: {:?}", text, error)
                        }
                        Ok(nested) => rules.extend(nested),
                    }
                }
                return Ok(if matches { rules } else { vec![] });
            }
            AtPrelude::CounterStyle(name) => {
                return Ok(counter_style::parse_rule_body(input)
                    .map(|rule| TopLevelRule::CounterStyle(name, rule))
                    .into_iter()
                    .collect());
            }
            AtPrelude::FontFace => {
                return Ok(parse_font_face(input, &self.base_dir)
                    .map(TopLevelRule::FontFace)
                    .into_iter()
                    .collect());
            }
        };
        // a rule for a list of selectors is a rule for each of them
        let start = input.state();
        let mut rules = vec![];
        for (index, selector) in prelude.into_iter().enumerate() {
            if index > 0 {
                input.reset(&start);
            }
            let body = parse_page_body(input);
            rules.push(TopLevelRule::Style(QualifiedRule {
                selectors: GeneralizedSelector::AtPage(selector),
                properties: body.properties,
                margin_boxes: body.margin_boxes,
                footnote_area: body.footnote_area,
                page_label: body.page_label,
            }));
        }
        Ok(rules)
    }
}

#[derive(Default)]
struct PageBody {
    properties: PropertyDeclarationBlock,
    content: Option<Vec<ContentItem>>,
    margin_boxes: Vec<MarginBoxRule>,
    footnote_area: Vec<PropertyDeclarationBlock>,
    page_label: Option<PageLabelSpec>,
}

enum PageBodyItem {
    Declaration(ParsedDeclaration),
    Content(Vec<ContentItem>),
    PageLabel(PageLabelSpec),
    MarginBox(MarginBoxRule),
    FootnoteArea(PropertyDeclarationBlock),
}

/// Parses the contents of an `@page` rule or of a margin at-rule.
fn parse_page_body(input: &mut Parser) -> PageBody {
    let mut body = PageBody::default();
    for item in RuleBodyParser::new(input, &mut PageBodyParser) {
        match item {
            Ok(PageBodyItem::Declaration(decl)) => body.properties.declarations.push(decl),
            Ok(PageBodyItem::Content(content)) => body.content = Some(content),
            Ok(PageBodyItem::PageLabel(label)) => body.page_label = Some(label),
            Ok(PageBodyItem::MarginBox(margin_box)) => body.margin_boxes.push(margin_box),
            Ok(PageBodyItem::FootnoteArea(area)) => body.footnote_area.push(area),
            Err((error, text, _location)) => warn_declaration(text, &error),
        }
    }
    body
}

/// `auto | none | <string>* counter(page [, <counter-style>])`
fn parse_page_label<'i>(
    input: &mut Parser<'i>,
) -> Result<PageLabelSpec, ParseError<StyleParseError>> {
    if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
        input.expect_exhausted()?;
        return Ok(PageLabelSpec::Auto);
    }
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        input.expect_exhausted()?;
        return Ok(PageLabelSpec::None);
    }
    let items = parse_content(input)?;
    // a prefix of strings, then the number of the page: nothing else makes a label
    let numbered = items
        .iter()
        .position(|item| matches!(item, ContentItem::Counter(..)));
    let valid = numbered.is_some_and(|at| {
        items[..at]
            .iter()
            .all(|item| matches!(item, ContentItem::String(_)))
            && matches!(items[at], ContentItem::Counter(CounterName::Page, _))
    });
    if !valid {
        return Err(ParseError {
            kind: cssparser::ParseErrorKind::Custom(StyleParseError::InvalidValue),
        });
    }
    Ok(PageLabelSpec::Content(items))
}

fn parse_content<'i>(
    input: &mut Parser<'i>,
) -> Result<Vec<ContentItem>, ParseError<StyleParseError>> {
    let mut items = vec![];
    while !input.is_exhausted() {
        let token = input.next()?.clone();
        match token {
            cssparser::Token::QuotedString(string) => {
                items.push(ContentItem::String(string.to_string()))
            }
            cssparser::Token::Ident(ref ident)
                if ident.eq_ignore_ascii_case("none") || ident.eq_ignore_ascii_case("normal") => {}
            cssparser::Token::Function(ref name) if name.eq_ignore_ascii_case("counter") => {
                let item = input.parse_nested_block(|input| {
                    let counter = input.expect_ident()?.clone();
                    let counter = match_ignore_ascii_case! { &counter,
                        "page" => CounterName::Page,
                        "pages" => CounterName::Pages,
                        _ => return Err(ParseError { kind: cssparser::ParseErrorKind::Custom(StyleParseError::InvalidValue) }),
                    };
                    let style = super::properties::generated::counter_style_ref(input)?;
                    Ok(ContentItem::Counter(counter, style))
                })?;
                items.push(item);
            }
            cssparser::Token::Function(ref name) if name.eq_ignore_ascii_case("string") => {
                let item = input.parse_nested_block(|input| {
                    let name = input.expect_ident()?.to_string();
                    let selector = if input.try_parse(|input| input.expect_comma()).is_ok() {
                        let which = input.expect_ident()?.clone();
                        match_ignore_ascii_case! { &which,
                            "first" => StringSelector::First,
                            "start" => StringSelector::Start,
                            "last" => StringSelector::Last,
                            "first-except" => StringSelector::FirstExcept,
                            _ => return Err(ParseError { kind: cssparser::ParseErrorKind::Custom(StyleParseError::InvalidValue) }),
                        }
                    } else {
                        StringSelector::First
                    };
                    input.expect_exhausted()?;
                    Ok(ContentItem::NamedString(name, selector))
                })?;
                items.push(item);
            }
            // `attr()` and other functions are not supported; skip one item rather
            // than dropping the whole declaration
            cssparser::Token::Function(ref name) => {
                input.parse_nested_block(|input| {
                    // consume the arguments: `parse_nested_block` fails if anything is left over
                    while input.next_including_whitespace_and_comments().is_ok() {}
                    Ok::<_, ParseError<StyleParseError>>(())
                })?;
                warn!("Unsupported content function {:?}, ignoring it", name);
            }
            _ => warn!("Unsupported value in `content`, ignoring it"),
        }
    }
    Ok(items)
}

/// Whether any component of a margin declaration is `auto`.
fn has_auto_margin(declaration: &PropertyDeclaration) -> bool {
    use super::properties::specified::{AutoOrQuantityOrPercentage, Position};

    fn is_auto(value: &AutoOrQuantityOrPercentage) -> bool {
        matches!(value, AutoOrQuantityOrPercentage::Auto)
    }

    match declaration {
        PropertyDeclaration::Position(Position::Margin(list)) => {
            list.elements().iter().any(is_auto)
        }
        PropertyDeclaration::Position(
            Position::MarginTop(value)
            | Position::MarginBottom(value)
            | Position::MarginLeft(value)
            | Position::MarginRight(value),
        ) => is_auto(value),
        _ => false,
    }
}

struct PageBodyParser;

impl<'i> cssparser::DeclarationParser<'i> for PageBodyParser {
    type Declaration = PageBodyItem;
    type Error = StyleParseError;

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _declaration_start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<Self::Error>> {
        if name.eq_ignore_ascii_case("content") {
            return Ok(PageBodyItem::Content(parse_content(input)?));
        }
        if name.eq_ignore_ascii_case("-umbruch-page-label") {
            return Ok(PageBodyItem::PageLabel(parse_page_label(input)?));
        }
        // Custom properties and values with `var()` are kept as text, as in a style rule; they are
        // substituted where the style of the page is computed (see `layout::pages`).
        let state = input.state();
        let start = input.position();
        while input.next_including_whitespace_and_comments().is_ok() {}
        let (text, important) = split_important(input.slice_from(start).trim());
        if custom::is_custom_property(&name) {
            let declaration = PropertyDeclaration::Custom(CustomDeclaration {
                name: name.to_string(),
                value: text.to_owned(),
            });
            return Ok(PageBodyItem::Declaration(ParsedDeclaration {
                declaration,
                important,
            }));
        }
        if custom::contains_var(text) {
            // the property must be known; the value is parsed once the custom properties are
            if let Err(error) =
                Parser::new("").parse_entirely(|input| parse_property(name.clone(), input))
            {
                if matches!(
                    error.kind,
                    cssparser::ParseErrorKind::Custom(StyleParseError::UnknownProperty { .. })
                ) {
                    return Err(ParseError::custom(StyleParseError::UnknownProperty {
                        name: name.to_string(),
                    }));
                }
            }
            let declaration = PropertyDeclaration::Unparsed(UnparsedDeclaration {
                name: name.to_string(),
                value: text.to_owned(),
            });
            return Ok(PageBodyItem::Declaration(ParsedDeclaration {
                declaration,
                important,
            }));
        }
        input.reset(&state);
        let declaration = input.parse_until_before(cssparser::Delimiter::Bang, |input| {
            parse_property(name, input)
        })?;
        let important = input.try_parse(cssparser::parse_important).is_ok();
        // `auto` is not a valid page margin (CSS Paged Media 3, § 7.1). It would resolve to a
        // margin of zero and silently remove the page margin, so the declaration is rejected and
        // the default margin from the user agent stylesheet stays in effect.
        if has_auto_margin(&declaration) {
            return Err(ParseError {
                kind: cssparser::ParseErrorKind::Custom(StyleParseError::InvalidValue),
            });
        }
        Ok(PageBodyItem::Declaration(ParsedDeclaration {
            declaration,
            important,
        }))
    }
}

enum PageAtRule {
    MarginBox(MarginBoxKind),
    FootnoteArea,
}

impl<'i> AtRuleParser<'i> for PageBodyParser {
    type Prelude = PageAtRule;
    type AtRule = PageBodyItem;
    type Error = StyleParseError;

    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        _input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<Self::Error>> {
        if name.eq_ignore_ascii_case("footnote") {
            return Ok(PageAtRule::FootnoteArea);
        }
        MarginBoxKind::from_name(&name)
            .map(PageAtRule::MarginBox)
            .ok_or_else(|| ParseError::from_basic_kind(BasicParseErrorKind::AtRuleInvalid))
    }

    fn parse_block<'t>(
        &mut self,
        rule: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::AtRule, ParseError<Self::Error>> {
        match rule {
            PageAtRule::FootnoteArea => Ok(PageBodyItem::FootnoteArea(
                PropertyDeclarationBlock::parse_declarations(input),
            )),
            PageAtRule::MarginBox(kind) => {
                let body = parse_page_body(input);
                Ok(PageBodyItem::MarginBox(MarginBoxRule {
                    kind,
                    properties: body.properties,
                    content: body.content,
                }))
            }
        }
    }
}

impl<'i> QualifiedRuleParser<'i> for PageBodyParser {
    type Prelude = ();
    type QualifiedRule = PageBodyItem;
    type Error = StyleParseError;
}

impl<'i> RuleBodyItemParser<'i, PageBodyItem, StyleParseError> for PageBodyParser {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

/// An identifier (`#id`, `.class`, ...) as it appears in a selector.
///
/// `selectors` needs its types to be serializable with [`ToCss`], which cannot be implemented for
/// the types of html5ever, so we wrap them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct CssIdent(pub LocalName);

impl<'a> From<&'a str> for CssIdent {
    fn from(s: &'a str) -> Self {
        CssIdent(LocalName::from(s))
    }
}

impl ToCss for CssIdent {
    fn to_css<W: std::fmt::Write>(&self, dest: &mut W) -> std::fmt::Result {
        cssparser::serialize_identifier(&self.0, dest)
    }
}

impl PrecomputedHash for CssIdent {
    fn precomputed_hash(&self) -> u32 {
        self.0.precomputed_hash()
    }
}

impl std::borrow::Borrow<LocalName> for CssIdent {
    fn borrow(&self) -> &LocalName {
        &self.0
    }
}

/// The namespace of a selector, see [`CssIdent`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct CssNamespace(pub Namespace);

impl<'a> From<&'a str> for CssNamespace {
    fn from(s: &'a str) -> Self {
        CssNamespace(Namespace::from(s))
    }
}

impl ToCss for CssNamespace {
    fn to_css<W: std::fmt::Write>(&self, dest: &mut W) -> std::fmt::Result {
        cssparser::serialize_identifier(&self.0, dest)
    }
}

impl PrecomputedHash for CssNamespace {
    fn precomputed_hash(&self) -> u32 {
        self.0.precomputed_hash()
    }
}

impl std::borrow::Borrow<Namespace> for CssNamespace {
    fn borrow(&self) -> &Namespace {
        &self.0
    }
}

/// The value of an attribute selector, see [`CssIdent`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct CssString(pub String);

impl<'a> From<&'a str> for CssString {
    fn from(s: &'a str) -> Self {
        CssString(s.to_owned())
    }
}

impl AsRef<str> for CssString {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl ToCss for CssString {
    fn to_css<W: std::fmt::Write>(&self, dest: &mut W) -> std::fmt::Result {
        cssparser::serialize_string(&self.0, dest)
    }
}

#[derive(Debug, Clone)]
pub struct Selectors;

impl SelectorImpl for Selectors {
    type ExtraMatchingData<'a> = ();
    type AttrValue = CssString;
    type Identifier = CssIdent;
    type LocalName = CssIdent;
    type NamespacePrefix = CssIdent;
    type NamespaceUrl = CssNamespace;
    type BorrowedNamespaceUrl = Namespace;
    type BorrowedLocalName = LocalName;

    type NonTSPseudoClass = PseudoClass;
    type PseudoElement = PseudoElement;
}

#[derive(PartialEq, Eq, Clone, Debug, Hash)]
pub enum PseudoClass {
    AnyLink,
    Link,
    Visited,
    Active,
    Focus,
    Hover,
    Enabled,
    Disabled,
    Checked,
    Indeterminate,
    MathAccent,
    MathAccentUnder,
    /// `:lang(en, "de-*")`: the language ranges, in the order written.
    Lang(Box<[Box<str>]>),
    /// `:dir(ltr)` and `:dir(rtl)`: the directionality of the element in the document.
    Dir(TextDirection),
}

/// The argument of `:dir()`.
#[derive(PartialEq, Eq, Clone, Copy, Debug, Hash)]
pub enum TextDirection {
    Ltr,
    Rtl,
}

impl NonTSPseudoClass for PseudoClass {
    fn is_active_or_hover(&self) -> bool {
        match self {
            PseudoClass::Active | PseudoClass::Hover => true,
            _ => false,
        }
    }
    fn is_user_action_state(&self) -> bool {
        false
    }
}

impl ToCss for PseudoClass {
    fn to_css<W>(&self, dest: &mut W) -> std::fmt::Result
    where
        W: std::fmt::Write,
    {
        match self {
            PseudoClass::Lang(ranges) => {
                dest.write_str(":lang(")?;
                for (index, range) in ranges.iter().enumerate() {
                    if index > 0 {
                        dest.write_str(", ")?;
                    }
                    cssparser::serialize_string(range, dest)?;
                }
                return dest.write_str(")");
            }
            PseudoClass::Dir(direction) => {
                return dest.write_str(match direction {
                    TextDirection::Ltr => ":dir(ltr)",
                    TextDirection::Rtl => ":dir(rtl)",
                });
            }
            _ => {}
        }
        dest.write_str(match *self {
            PseudoClass::AnyLink => ":any-link",
            PseudoClass::Link => ":link",
            PseudoClass::Visited => ":visited",
            PseudoClass::Active => ":active",
            PseudoClass::Focus => ":focus",
            PseudoClass::Hover => ":hover",
            PseudoClass::Enabled => ":enabled",
            PseudoClass::Disabled => ":disabled",
            PseudoClass::Checked => ":checked",
            PseudoClass::Indeterminate => ":indeterminate",
            PseudoClass::MathAccent => ":-umbruch-accent",
            PseudoClass::MathAccentUnder => ":-umbruch-accentunder",
            PseudoClass::Lang(_) | PseudoClass::Dir(_) => unreachable!(),
        })
    }
}

/// The pseudo-elements that generate content (`::before` and `::after`) and the one of the
/// marker of a list item (`::marker`).
/// https://www.w3.org/TR/css-pseudo-4/#generated-content
#[derive(PartialEq, Eq, Clone, Copy, Debug, Hash)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    FootnoteCall,
    FootnoteMarker,
}

impl ToCss for PseudoElement {
    fn to_css<W>(&self, dest: &mut W) -> std::fmt::Result
    where
        W: std::fmt::Write,
    {
        dest.write_str(match *self {
            PseudoElement::Before => "::before",
            PseudoElement::After => "::after",
            PseudoElement::Marker => "::marker",
            PseudoElement::FootnoteCall => "::footnote-call",
            PseudoElement::FootnoteMarker => "::footnote-marker",
        })
    }
}

impl selectors::parser::PseudoElement for PseudoElement {
    /// `::before::marker` and `::after::marker` are valid selectors.
    fn valid_after_before_or_after(&self) -> bool {
        matches!(self, PseudoElement::Marker)
    }

    /// `::before` and `::after` are the ones that `::marker` can follow.
    fn is_before_or_after(&self) -> bool {
        matches!(self, PseudoElement::Before | PseudoElement::After)
    }
}

/// Selectors that were written as the argument of a query (not in a style sheet), to be matched
/// against elements with [`QuerySelectors::matches`].
pub(crate) struct QuerySelectors(SelectorList<Selectors>);

impl QuerySelectors {
    /// Parses a selector list. A selector for a pseudo-element (`p::before`) is refused: a query
    /// finds elements.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let mut parser = Parser::new(text);
        let list = parser
            .parse_entirely(|input| {
                SelectorList::parse(&SelectorParser::default(), input, ParseRelative::No)
                    .map_err(|error| error.into::<StyleParseError>())
            })
            .map_err(|error| format!("`{text}` is not a selector: {:?}", error.kind))?;
        if list
            .slice()
            .iter()
            .any(|selector| selector.pseudo_elements().iter().next().is_some())
        {
            return Err(format!("`{text}` selects a pseudo-element, not an element"));
        }
        Ok(QuerySelectors(list))
    }

    pub(crate) fn matches(&self, element: &ElementRef) -> bool {
        let mut caches = SelectorCaches::default();
        let mut context = matching::MatchingContext::new(
            matching::MatchingMode::Normal,
            None,
            &mut caches,
            QuirksMode::NoQuirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        self.0
            .slice()
            .iter()
            .any(|selector| matching::matches_selector(selector, 0, None, element, &mut context))
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct SelectorParser {
    user_agent: bool,
}

impl<'i> selectors::Parser<'i> for SelectorParser {
    type Impl = Selectors;
    type Error = SelectorParseErrorKind;

    fn parse_is_and_where(&self) -> bool {
        true
    }

    fn parse_has(&self) -> bool {
        true
    }

    fn parse_pseudo_element(
        &self,
        name: CowRcStr<'i>,
    ) -> Result<PseudoElement, ParseError<SelectorParseErrorKind>> {
        // (`:before` and `:after` with a single colon are recognized by the selector parser)
        if name.eq_ignore_ascii_case("before") {
            Ok(PseudoElement::Before)
        } else if name.eq_ignore_ascii_case("after") {
            Ok(PseudoElement::After)
        } else if name.eq_ignore_ascii_case("marker") {
            Ok(PseudoElement::Marker)
        } else if name.eq_ignore_ascii_case("footnote-call") {
            Ok(PseudoElement::FootnoteCall)
        } else if name.eq_ignore_ascii_case("footnote-marker") {
            Ok(PseudoElement::FootnoteMarker)
        } else {
            Err(ParseError::custom(
                SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
            ))
        }
    }

    /// `:lang()` takes a list of language ranges (identifiers or strings) and `:dir()` one of
    /// `ltr` and `rtl`.
    fn parse_non_ts_functional_pseudo_class(
        &self,
        name: CowRcStr<'i>,
        parser: &mut Parser<'i>,
        _after_part: bool,
    ) -> Result<PseudoClass, ParseError<SelectorParseErrorKind>> {
        if name.eq_ignore_ascii_case("lang") {
            let ranges = parser.parse_comma_separated(|input| {
                let token = input.next()?.clone();
                match token {
                    Token::Ident(range) | Token::QuotedString(range) => {
                        Ok(Box::<str>::from(&*range))
                    }
                    _ => Err(input.new_error_for_next_token()),
                }
            })?;
            Ok(PseudoClass::Lang(ranges.into_boxed_slice()))
        } else if name.eq_ignore_ascii_case("dir") {
            let ident = parser.expect_ident()?;
            if ident.eq_ignore_ascii_case("ltr") {
                Ok(PseudoClass::Dir(TextDirection::Ltr))
            } else if ident.eq_ignore_ascii_case("rtl") {
                Ok(PseudoClass::Dir(TextDirection::Rtl))
            } else {
                Err(ParseError::custom(
                    SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                ))
            }
        } else {
            Err(ParseError::custom(
                SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
            ))
        }
    }

    fn parse_non_ts_pseudo_class(
        &self,
        name: CowRcStr<'i>,
    ) -> Result<PseudoClass, ParseError<SelectorParseErrorKind>> {
        use self::PseudoClass::*;
        if name.eq_ignore_ascii_case("any-link") {
            Ok(AnyLink)
        } else if name.eq_ignore_ascii_case("link") {
            Ok(Link)
        } else if name.eq_ignore_ascii_case("visited") {
            Ok(Visited)
        } else if name.eq_ignore_ascii_case("active") {
            Ok(Active)
        } else if name.eq_ignore_ascii_case("focus") {
            Ok(Focus)
        } else if name.eq_ignore_ascii_case("hover") {
            Ok(Hover)
        } else if name.eq_ignore_ascii_case("enabled") {
            Ok(Enabled)
        } else if name.eq_ignore_ascii_case("disabled") {
            Ok(Disabled)
        } else if name.eq_ignore_ascii_case("checked") {
            Ok(Checked)
        } else if name.eq_ignore_ascii_case("indeterminate") {
            Ok(Indeterminate)
        } else if self.user_agent && name.eq_ignore_ascii_case("-umbruch-accent") {
            Ok(MathAccent)
        } else if self.user_agent && name.eq_ignore_ascii_case("-umbruch-accentunder") {
            Ok(MathAccentUnder)
        } else {
            Err(ParseError::custom(
                SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
            ))
        }
    }
}

/// Whether the text of a declaration is about a property that only SVG elements have.
fn is_svg_property(declaration: &str) -> bool {
    const PROPERTIES: &[&str] = &[
        "alignment-baseline",
        "baseline-shift",
        "clip-path",
        "clip-rule",
        "color-interpolation",
        "color-interpolation-filters",
        "dominant-baseline",
        "fill",
        "fill-opacity",
        "fill-rule",
        "filter",
        "flood-color",
        "flood-opacity",
        "lighting-color",
        "marker",
        "marker-end",
        "marker-mid",
        "marker-start",
        "mask",
        "mask-type",
        "mix-blend-mode",
        "paint-order",
        "shape-rendering",
        "stop-color",
        "stop-opacity",
        "stroke",
        "stroke-dasharray",
        "stroke-dashoffset",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-miterlimit",
        "stroke-opacity",
        "stroke-width",
        "text-anchor",
        "text-rendering",
        "vector-effect",
    ];
    let name = declaration
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    PROPERTIES.contains(&name.as_str())
}

/// What is nested in a style rule: the style sheet of its `@media` and rules.
struct Nesting<'a> {
    /// The selectors of the rule that a nested rule refers to with `&`.
    selectors: &'a SelectorList<Selectors>,
    /// The text of the selectors.
    selector_text: &'a str,
    media: MediaEnv,
    base_dir: &'a Path,
    selector_parser: SelectorParser,
}

/// An item of the body of a style rule.
enum BodyItem {
    Declaration(ParsedDeclaration),
    /// The rules of a nested rule or `@media`, and the declarations that were written (as text)
    /// before it.
    Rules {
        rules: Vec<TopLevelRule>,
        raw: Vec<RawDeclaration>,
    },
}

/// Reads the body of a style rule: declarations and, if `nesting` is set, nested rules.
struct StyleBodyParser<'a> {
    raw: Vec<RawDeclaration>,
    nesting: Option<Nesting<'a>>,
}

impl StyleBodyParser<'_> {
    fn invalid<'i>(&self, input: &Parser<'i>) -> ParseError<StyleParseError> {
        ParseError::custom(StyleParseError::InvalidValue)
    }
}

/// Reads the body of a style rule. A rule inside of it is the rule of the selector and its
/// parent, so the declarations after a nested rule are a rule of their own: they come after it
/// in the cascade.
fn parse_style_block(
    selectors: SelectorList<Selectors>,
    selector_text: &str,
    input: &mut Parser,
    media: MediaEnv,
    base_dir: &Path,
    selector_parser: SelectorParser,
) -> Vec<TopLevelRule> {
    let mut body_parser = StyleBodyParser {
        raw: vec![],
        nesting: Some(Nesting {
            selectors: &selectors,
            selector_text,
            media,
            base_dir,
            selector_parser,
        }),
    };
    let mut rules = vec![];
    let mut block = PropertyDeclarationBlock::new();
    for item in RuleBodyParser::new(input, &mut body_parser) {
        match item {
            Ok(BodyItem::Declaration(declaration)) => block.declarations.push(declaration),
            Ok(BodyItem::Rules { rules: nested, raw }) => {
                block.raw = raw;
                if !block.is_empty() {
                    let block = std::mem::take(&mut block);
                    rules.push(TopLevelRule::Style(QualifiedRule::new(
                        selectors.clone(),
                        block,
                    )));
                }
                rules.extend(nested);
            }
            Err((error, text, _location)) => {
                if !is_svg_property(text) {
                    warn_declaration(text, &error)
                }
            }
        }
    }
    block.raw = body_parser.raw;
    if !block.is_empty() || rules.is_empty() {
        rules.push(TopLevelRule::Style(QualifiedRule::new(selectors, block)));
    }
    rules
}

impl<'i> cssparser::DeclarationParser<'i> for StyleBodyParser<'_> {
    type Declaration = BodyItem;
    type Error = StyleParseError;

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _declaration_start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<Self::Error>> {
        // keep the text of the value, whether Umbruch knows the property or not
        let state = input.state();
        let start = input.position();
        let mut has_block = false;
        while let Ok(token) = input.next_including_whitespace_and_comments() {
            has_block |= matches!(token, cssparser::Token::CurlyBracketBlock);
        }
        let text = input.slice_from(start).trim();
        let is_custom = custom::is_custom_property(&name);
        // The value of a property cannot hold a block. What looks like a declaration and has one
        // is a nested rule: `a:hover { ... }`.
        if has_block && !is_custom {
            return Err(ParseError::custom(StyleParseError::InvalidValue));
        }
        let (text, important) = split_important(text);
        if is_custom {
            self.raw.push(RawDeclaration {
                name: name.to_string(),
                value: text.to_owned(),
                important,
            });
            let declaration = PropertyDeclaration::Custom(CustomDeclaration {
                name: name.to_string(),
                value: text.to_owned(),
            });
            return Ok(BodyItem::Declaration(ParsedDeclaration {
                declaration,
                important,
            }));
        }
        if custom::contains_var(text) {
            // The property must be known. A value that is empty or not valid does tell
            // (it is not an unknown property that fails), the real one is only parsed once the
            // custom properties are.
            if let Err(error) =
                Parser::new("").parse_entirely(|input| parse_property(name.clone(), input))
            {
                if matches!(
                    error.kind,
                    cssparser::ParseErrorKind::Custom(StyleParseError::UnknownProperty { .. })
                ) {
                    return Err(ParseError::custom(StyleParseError::UnknownProperty {
                        name: name.to_string(),
                    }));
                }
            }
            self.raw.push(RawDeclaration {
                name: name.to_string(),
                value: text.to_owned(),
                important,
            });
            let declaration = PropertyDeclaration::Unparsed(UnparsedDeclaration {
                name: name.to_string(),
                value: text.to_owned(),
            });
            return Ok(BodyItem::Declaration(ParsedDeclaration {
                declaration,
                important,
            }));
        }
        self.raw.push(RawDeclaration {
            name: name.to_string(),
            value: text.to_owned(),
            important,
        });
        input.reset(&state);
        // the value ends at `!important`
        let declaration = input.parse_until_before(cssparser::Delimiter::Bang, |input| {
            parse_property(name, input)
        })?;
        let important = input.try_parse(cssparser::parse_important).is_ok();
        Ok(BodyItem::Declaration(ParsedDeclaration {
            declaration,
            important,
        }))
    }
}

/// The declaration of a property that uses `var()`, with the custom properties of the element
/// substituted. If the value is not valid, the property is `unset`, as CSS prescribes (`None`
/// if that is not possible either).
pub fn resolve_unparsed(
    unparsed: &UnparsedDeclaration,
    custom: &CustomProperties,
) -> Option<PropertyDeclaration<'static>> {
    let parsed = custom::substitute(&unparsed.value, &mut |name| {
        custom.get(name).map(str::to_owned)
    })
    .ok_or("a custom property is missing")
    .and_then(|text| {
        Parser::new(&text)
            .parse_entirely(|input| parse_property(CowRcStr::from(unparsed.name.as_str()), input))
            .map_err(|_| "not a valid value")
    });
    match parsed {
        Ok(declaration) => Some(declaration),
        Err(reason) => {
            warn!(
                "Invalid `{}: {}` ({})",
                unparsed.name, unparsed.value, reason
            );
            Parser::new("unset")
                .parse_entirely(|input| {
                    Ok::<_, ParseError<()>>(
                        CssWideDeclaration::parse(&unparsed.name, input).ok_or(()),
                    )
                })
                .ok()
                .and_then(Result::ok)
                .map(PropertyDeclaration::CssWide)
        }
    }
}

/// Splits `!important` off the end of the text of a value.
fn split_important(text: &str) -> (&str, bool) {
    let Some(bang) = text.rfind('!') else {
        return (text, false);
    };
    if text[bang + 1..].trim().eq_ignore_ascii_case("important") {
        (text[..bang].trim_end(), true)
    } else {
        (text, false)
    }
}

/// Parses the value of a property declaration, which may be a CSS-wide keyword like `inherit`.
pub(crate) fn parse_property<'i>(
    name: CowRcStr<'i>,
    input: &mut Parser<'i>,
) -> Result<PropertyDeclaration<'static>, ParseError<StyleParseError>> {
    // `word-wrap` is the legacy name of `overflow-wrap`
    let name = if name.eq_ignore_ascii_case("word-wrap") {
        CowRcStr::from("overflow-wrap")
    } else {
        name
    };
    if let Some(declaration) = CssWideDeclaration::parse(&name, input) {
        return Ok(PropertyDeclaration::CssWide(declaration));
    }
    if is_non_negative_property(&name) {
        // a negative length is not valid there: the whole declaration is dropped
        let state = input.state();
        let mut negative = false;
        while let Ok(token) = input.next() {
            use cssparser::Token;
            negative |= matches!(token,
                Token::Dimension { value, .. } | Token::Percentage { unit_value: value, .. } | Token::Number { value, .. } if *value < 0.0);
        }
        input.reset(&state);
        if negative {
            return Err(ParseError {
                kind: cssparser::ParseErrorKind::Custom(StyleParseError::InvalidValue),
            });
        }
    }
    PropertyDeclaration::parse_declaration(name, input)
}

/// The properties whose lengths (or numbers) must not be negative. The math functions in their
/// values are clamped instead, by `#[non_negative]` (see `specified::NonNegative`).
fn is_non_negative_property(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "padding"
        || name == "border-width"
        || name == "font-size"
        // a negative `font-size`, `line-height` or `font-stretch` in the shorthand is invalid too,
        // and rejecting the shorthand keeps it from smuggling a negative size past `font-size`
        || name == "font"
        || matches!(name.as_str(), "line-height" | "flex" | "flex-grow" | "flex-shrink" | "border-spacing")
        || name.starts_with("padding-")
        || (name.starts_with("border-") && name.ends_with("-width"))
        || matches!(
            name.trim_start_matches("min-").trim_start_matches("max-"),
            "width" | "height" | "inline-size" | "block-size"
        )
}

impl<'i> AtRuleParser<'i> for StyleBodyParser<'_> {
    /// Whether the media queries match: only `@media` can be nested.
    type Prelude = bool;
    type AtRule = BodyItem;
    type Error = StyleParseError;

    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<Self::Error>> {
        match &self.nesting {
            Some(nesting) if name.eq_ignore_ascii_case("media") => {
                let matches = super::media::matches(input, &nesting.media);
                // what is left of an invalid query is skipped with the rule
                while input.next().is_ok() {}
                Ok(matches)
            }
            _ => Err(ParseError::from_basic_kind(
                BasicParseErrorKind::AtRuleInvalid,
            )),
        }
    }

    fn parse_block<'t>(
        &mut self,
        matches: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::AtRule, ParseError<Self::Error>> {
        let Some(nesting) = &self.nesting else {
            return Err(ParseError::custom(StyleParseError::InvalidValue));
        };
        // the declarations and rules of the block are the ones of the parent
        let rules = parse_style_block(
            nesting.selectors.clone(),
            nesting.selector_text,
            input,
            nesting.media,
            nesting.base_dir,
            nesting.selector_parser,
        );
        let rules = if matches { rules } else { vec![] };
        Ok(BodyItem::Rules {
            rules,
            raw: std::mem::take(&mut self.raw),
        })
    }
}

impl<'i> QualifiedRuleParser<'i> for StyleBodyParser<'_> {
    type Prelude = (SelectorList<Selectors>, String);
    type QualifiedRule = BodyItem;
    type Error = StyleParseError;

    fn parse_prelude<'t>(
        &mut self,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<Self::Error>> {
        let Some(nesting) = &self.nesting else {
            return Err(ParseError::custom(StyleParseError::InvalidValue));
        };
        let text = resolve_nesting(input, nesting.selector_text)
            .ok_or_else(|| ParseError::custom(StyleParseError::InvalidValue))?;
        let selectors = SelectorList::parse(
            &nesting.selector_parser,
            &mut Parser::new(&text),
            ParseRelative::No,
        )
        .map_err(|error| match error.kind {
            cssparser::ParseErrorKind::Custom(kind) => {
                ParseError::custom(StyleParseError::from(kind))
            }
            cssparser::ParseErrorKind::Basic(_) => {
                ParseError::custom(StyleParseError::InvalidValue)
            }
        })?;
        Ok((selectors, text))
    }

    fn parse_block<'t>(
        &mut self,
        (selectors, text): Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::QualifiedRule, ParseError<Self::Error>> {
        let Some(nesting) = &self.nesting else {
            return Err(ParseError::custom(StyleParseError::InvalidValue));
        };
        let rules = parse_style_block(
            selectors,
            &text,
            input,
            nesting.media,
            nesting.base_dir,
            nesting.selector_parser,
        );
        Ok(BodyItem::Rules {
            rules,
            raw: std::mem::take(&mut self.raw),
        })
    }
}

impl<'i> RuleBodyItemParser<'i, BodyItem, StyleParseError> for StyleBodyParser<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        self.nesting.is_some()
    }
}

/// The selectors of a nested rule as the selectors of a rule of its own, in the text: `&` stands
/// for the selectors of the parent as `:is()` (which also gives the specificity that CSS
/// prescribes), and a selector without `&` is a descendant of it, or related to it by its first
/// combinator. https://www.w3.org/TR/css-nesting-1/#nest-selector
fn resolve_nesting(input: &mut Parser, parent: &str) -> Option<String> {
    fn copy(
        input: &mut Parser,
        parent: &str,
        out: &mut String,
        has_parent: &mut bool,
    ) -> Option<()> {
        use cssparser::Token;
        while let Ok(token) = input.next_including_whitespace_and_comments().cloned() {
            let (open, close) = match &token {
                Token::Delim('&') => {
                    *has_parent = true;
                    out.push_str(":is(");
                    out.push_str(parent);
                    out.push(')');
                    continue;
                }
                Token::Function(name) => {
                    cssparser::serialize_identifier(name, out).ok()?;
                    ("(", ")")
                }
                Token::ParenthesisBlock => ("(", ")"),
                Token::SquareBracketBlock => ("[", "]"),
                Token::CurlyBracketBlock => return None,
                token => {
                    ToCss::to_css(token, out).ok()?;
                    continue;
                }
            };
            out.push_str(open);
            input
                .parse_nested_block(|input| {
                    copy(input, parent, out, has_parent).ok_or_else(|| ParseError::<()>::custom(()))
                })
                .ok()?;
            out.push_str(close);
        }
        Some(())
    }

    let mut result = String::new();
    loop {
        let mut selector = String::new();
        let mut has_parent = false;
        // the selector ends at a comma of the list
        input
            .parse_until_before(cssparser::Delimiter::Comma, |input| {
                copy(input, parent, &mut selector, &mut has_parent)
                    .ok_or_else(|| ParseError::<()>::custom(()))
            })
            .ok()?;
        let selector = selector.trim();
        if selector.is_empty() {
            return None;
        }
        if !result.is_empty() {
            result.push_str(", ");
        }
        if !has_parent {
            result.push_str(":is(");
            result.push_str(parent);
            result.push_str(") ");
        }
        result.push_str(selector);
        if input.next().is_err() {
            return Some(result);
        }
    }
}

#[cfg(test)]
mod rule_index_tests {
    use super::*;
    use crate::tree::{DomRef, TreeLinked};

    fn elements(node: &DomRef, out: &mut Vec<ElementRef>) {
        if let Some(element) = node.clone().into_element_ref() {
            out.push(element);
        }
        for child in node.children() {
            elements(&child, out);
        }
    }

    /// The rules that match, found by trying every rule, as `matching_rules` returns them.
    fn every_rule(
        styles: &Styles,
        element: &ElementRef,
        pseudo: Option<PseudoElement>,
    ) -> Vec<(usize, u32)> {
        styles
            .rules_iter()
            .enumerate()
            .filter_map(|(index, rule)| {
                match pseudo {
                    None => rule.matching_specificity(element),
                    Some(pseudo) => rule.matching_pseudo_specificity(element, pseudo),
                }
                .map(|specificity| (index, specificity))
            })
            .collect()
    }

    #[test]
    fn the_index_finds_the_rules_that_every_rule_finds() {
        let mut styles = Styles::default();
        styles.parse_css(
            "p { color: red } #intro { color: blue } .note.wide { margin: 1em } \
             P.NOTE { margin: 2em } div > .note, aside p { padding: 1em } \
             *:first-child { color: green } [lang] { color: gray } \
             p::before { content: '>' } .note::after { content: '<' } ::marker { color: red } \
             foreignObject, svg rect { display: block } :is(.wide, #intro) { padding: 2em } \
             :not(p) { border: 1px solid }",
        );
        let dom = crate::parser::generate_render_tree(
            "<html><body><div><p id=intro class='note wide'>a</p><p class='note  note'>b</p>\
             <aside lang=de><p>c</p><span class=wide>d</span></aside>\
             <svg><foreignObject><p>e</p></foreignObject><rect/></svg></div></body></html>",
        );
        let mut all = vec![];
        elements(&dom, &mut all);
        assert!(all.len() > 10);
        let mut found = 0;
        for element in &all {
            for pseudo in [
                None,
                Some(PseudoElement::Before),
                Some(PseudoElement::After),
                Some(PseudoElement::Marker),
            ] {
                let expected = every_rule(&styles, element, pseudo);
                found += expected.len();
                assert_eq!(
                    styles.matching_rules(element, pseudo),
                    expected,
                    "{:?} {:?}",
                    element.name,
                    pseudo
                );
            }
        }
        assert!(found > 30, "{found}");
    }
}

#[cfg(test)]
mod unsupported_report_tests {
    use super::first_report;

    #[test]
    fn an_unsupported_property_is_reported_once_whatever_the_case() {
        assert!(first_report("some-unsupported-property"));
        assert!(!first_report("some-unsupported-property"));
        assert!(!first_report("SOME-Unsupported-Property"));
        assert!(first_report("another-unsupported-property"));
    }
}
