//! The values of the properties of generated content: `content`, `counter-reset`,
//! `counter-increment`, `counter-set` and `quotes`.
//!
//! https://www.w3.org/TR/css-content-3/ and https://www.w3.org/TR/css-lists-3/#auto-numbering

use super::super::counter_style::CounterStyleRef;
use super::super::parse::StyleParseError;
use super::specified::PropertyValue;
use cssparser::{ParseError, Parser, Token, match_ignore_ascii_case};

fn invalid<T>() -> Result<T, ParseError<StyleParseError>> {
    Err(ParseError::custom(StyleParseError::InvalidValue))
}

/// One component of the value of `content`.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentItem {
    String(String),
    /// `url()`: an image, which is a replaced inline box.
    Url(super::gradient::UrlImage),
    /// `counter(name, style)`
    Counter(String, CounterStyleRef),
    /// `counters(name, separator, style)`
    Counters(String, String, CounterStyleRef),
    /// `attr(name, fallback)`: the value of an attribute of the originating element, or the
    /// fallback string (empty if there is none) if the element has no such attribute.
    Attr(String, Option<String>),
    /// `target-counter(target, name, style)`: the value that the counter had at the element that
    /// the link `target` points at (CSS GCPM 3). The counter `page` is the page number.
    TargetCounter(LinkTarget, String, CounterStyleRef),
    /// `target-counters(target, name, separator, style)`
    TargetCounters(LinkTarget, String, String, CounterStyleRef),
    /// `target-text(target)`: the text of the element that the link points at.
    TargetText(LinkTarget),
    /// `leader(type)`: a string that is repeated to fill the rest of the line (CSS Generated
    /// Content 3, 2.5). This is the string: `.` for `dotted`, `_` for `solid`, a space for
    /// `space`.
    Leader(String),
    OpenQuote,
    CloseQuote,
    /// Like `open-quote` and `close-quote`, but without a quotation mark.
    NoOpenQuote,
    NoCloseQuote,
}

/// The link that `target-counter()` and its relatives follow: an `attr()` of the originating
/// element that holds a URL (`attr(href)`), or a `url()` that is written out.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkTarget {
    Attr(String),
    Url(String),
}

impl LinkTarget {
    fn parse<'i>(input: &mut Parser<'i>) -> Result<LinkTarget, ParseError<StyleParseError>> {
        if let Ok(url) = input.try_parse(|input| input.expect_url()) {
            return Ok(LinkTarget::Url(url.to_string()));
        }
        if let Ok(string) = input.try_parse(|input| input.expect_string_cloned()) {
            return Ok(LinkTarget::Url(string.to_string()));
        }
        input.expect_function_matching("attr")?;
        input.parse_nested_block(|input| {
            let name = input.expect_ident()?.to_string();
            // `attr(href url)`: the type that says the value is a URL is accepted
            let _ = input.try_parse(|input| input.expect_ident_matching("url"));
            input.expect_exhausted()?;
            Ok(LinkTarget::Attr(name))
        })
    }
}

/// The value of `content`.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Content {
    /// The initial value. A pseudo-element with `normal` content has no box.
    #[default]
    Normal,
    None,
    Items(Vec<ContentItem>),
}

/// The name of a counter: a custom identifier that is not one of the keywords that CSS reserves.
fn counter_name<'i>(input: &mut Parser<'i>) -> Result<String, ParseError<StyleParseError>> {
    let ident = input.expect_ident()?.clone();
    match_ignore_ascii_case! { &ident,
        "none" | "inherit" | "initial" | "unset" | "default" => invalid(),
        _ => Ok(ident.to_string()),
    }
}

/// The style of a counter after the comma of `counter()` and `counters()`: `decimal` unless the
/// style is known (a style that is not supported would be an error in CSS; falling back to
/// decimal keeps the number at least).
/// The style of a counter after the comma of `counter()` and `counters()`: `decimal` without one.
/// A name that no style has is `decimal` when the counter is written.
pub(crate) fn counter_style_ref<'i>(
    input: &mut Parser<'i>,
) -> Result<CounterStyleRef, ParseError<StyleParseError>> {
    if input.try_parse(|input| input.expect_comma()).is_err() {
        return Ok(CounterStyleRef::decimal());
    }
    // a name that no style has is `decimal` when the counter is written
    super::super::counter_style::parse_style(input)
}

impl<'i> PropertyValue<'i> for Content {
    type Error = StyleParseError;

    fn from_css_property_value(input: &mut Parser<'i>) -> Result<Self, ParseError<Self::Error>> {
        if input
            .try_parse(|input| input.expect_ident_matching("normal"))
            .is_ok()
        {
            input.expect_exhausted()?;
            return Ok(Content::Normal);
        }
        if input
            .try_parse(|input| input.expect_ident_matching("none"))
            .is_ok()
        {
            input.expect_exhausted()?;
            return Ok(Content::None);
        }
        let mut items = vec![];
        while !input.is_exhausted() {
            if let Ok(url) = input.try_parse(|input| input.expect_url()) {
                items.push(ContentItem::Url(super::gradient::UrlImage::new(&url)));
                continue;
            }
            let token = input.next()?.clone();
            let item = match token {
                Token::QuotedString(string) => ContentItem::String(string.to_string()),
                Token::Ident(ref ident) => match_ignore_ascii_case! { ident,
                    "open-quote" => ContentItem::OpenQuote,
                    "close-quote" => ContentItem::CloseQuote,
                    "no-open-quote" => ContentItem::NoOpenQuote,
                    "no-close-quote" => ContentItem::NoCloseQuote,
                    _ => return invalid(),
                },
                Token::Function(ref name) => match_ignore_ascii_case! { name,
                    "counter" => input.parse_nested_block(|input| {
                        let name = counter_name(input)?;
                        let style = counter_style_ref(input)?;
                        input.expect_exhausted()?;
                        Ok(ContentItem::Counter(name, style))
                    })?,
                    "counters" => input.parse_nested_block(|input| {
                        let name = counter_name(input)?;
                        input.expect_comma()?;
                        let separator = input.expect_string()?.to_string();
                        let style = counter_style_ref(input)?;
                        input.expect_exhausted()?;
                        Ok(ContentItem::Counters(name, separator, style))
                    })?,
                    "target-counter" => input.parse_nested_block(|input| {
                        let target = LinkTarget::parse(input)?;
                        input.expect_comma()?;
                        let name = counter_name(input)?;
                        let style = counter_style_ref(input)?;
                        input.expect_exhausted()?;
                        Ok(ContentItem::TargetCounter(target, name, style))
                    })?,
                    "target-counters" => input.parse_nested_block(|input| {
                        let target = LinkTarget::parse(input)?;
                        input.expect_comma()?;
                        let name = counter_name(input)?;
                        input.expect_comma()?;
                        let separator = input.expect_string()?.to_string();
                        let style = counter_style_ref(input)?;
                        input.expect_exhausted()?;
                        Ok(ContentItem::TargetCounters(target, name, separator, style))
                    })?,
                    "leader" => input.parse_nested_block(|input| {
                        let pattern = match input.next()?.clone() {
                            Token::Ident(ident) => match_ignore_ascii_case! { &ident,
                                "dotted" => ".".to_owned(),
                                "solid" => "_".to_owned(),
                                "space" => " ".to_owned(),
                                _ => return invalid(),
                            },
                            // (line breaks in the string are ignored)
                            Token::QuotedString(string) => string.chars().filter(|ch| !matches!(ch, '\n' | '\r')).collect(),
                            _ => return invalid(),
                        };
                        if pattern.is_empty() {
                            return invalid();
                        }
                        input.expect_exhausted()?;
                        Ok(ContentItem::Leader(pattern))
                    })?,
                    "target-text" => input.parse_nested_block(|input| {
                        let target = LinkTarget::parse(input)?;
                        // `content` is the default and the only one that is supported
                        if input.try_parse(|input| input.expect_comma()).is_ok() {
                            input.expect_ident_matching("content")?;
                        }
                        input.expect_exhausted()?;
                        Ok(ContentItem::TargetText(target))
                    })?,
                    "attr" => input.parse_nested_block(|input| {
                        let name = input.expect_ident()?.to_string();
                        let fallback = if input.try_parse(|input| input.expect_comma()).is_ok() {
                            Some(input.expect_string()?.to_string())
                        } else {
                            None
                        };
                        input.expect_exhausted()?;
                        Ok(ContentItem::Attr(name, fallback))
                    })?,
                    _ => return invalid(),
                },
                _ => return invalid(),
            };
            items.push(item);
        }
        if items.is_empty() {
            return invalid();
        }
        Ok(Content::Items(items))
    }
}

/// The counters of `counter-reset`, `counter-increment` and `counter-set`, with the integer that
/// was written (the default depends on the property: 0, 1 and 0).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CounterList(pub Vec<(String, Option<i32>)>);

impl<'i> PropertyValue<'i> for CounterList {
    type Error = StyleParseError;

    fn from_css_property_value(input: &mut Parser<'i>) -> Result<Self, ParseError<Self::Error>> {
        if input
            .try_parse(|input| input.expect_ident_matching("none"))
            .is_ok()
        {
            input.expect_exhausted()?;
            return Ok(CounterList::default());
        }
        let mut counters = vec![];
        while !input.is_exhausted() {
            let name = counter_name(input)?;
            let value = input
                .try_parse(|input| {
                    if let Ok(value) = super::calc::parse_integer(input) {
                        return Ok(value);
                    }
                    match input.next()? {
                        Token::Number {
                            int_value: Some(value),
                            ..
                        } => Ok(*value),
                        _ => invalid(),
                    }
                })
                .ok();
            counters.push((name, value));
        }
        if counters.is_empty() {
            return invalid();
        }
        Ok(CounterList(counters))
    }
}

/// One component of the value that `string-set` gives a named string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StringPart {
    String(String),
    /// `content()` or `content(text)`: the text of the element, without generated content.
    Text,
    /// `content(first-letter)`: the first letter of the text.
    FirstLetter,
    /// `content(before)` and `content(after)`: the generated content of the pseudo-elements is
    /// not read, so these are empty.
    Generated,
    /// `attr(name)`: the value of the attribute, empty if there is none.
    Attr(String),
}

/// The value of `string-set` (CSS GCPM 3): named strings with the value that the element gives
/// them, `none` if empty.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StringSet(pub Vec<(String, Vec<StringPart>)>);

impl<'i> PropertyValue<'i> for StringSet {
    type Error = StyleParseError;

    fn from_css_property_value(input: &mut Parser<'i>) -> Result<Self, ParseError<Self::Error>> {
        if input
            .try_parse(|input| input.expect_ident_matching("none"))
            .is_ok()
        {
            input.expect_exhausted()?;
            return Ok(StringSet::default());
        }
        let mut strings = vec![];
        loop {
            let name = counter_name(input)?;
            let mut parts = vec![];
            while !input.is_exhausted() {
                if input.try_parse(|input| input.expect_comma()).is_ok() {
                    break;
                }
                let token = input.next()?.clone();
                parts.push(match token {
                    Token::QuotedString(string) => StringPart::String(string.to_string()),
                    Token::Function(ref function) => match_ignore_ascii_case! { function,
                        "content" => input.parse_nested_block(|input| {
                            let part = match input.try_parse(|input| input.expect_ident_cloned()) {
                                Err(_) => StringPart::Text,
                                Ok(ident) => match_ignore_ascii_case! { &ident,
                                    "text" => StringPart::Text,
                                    "first-letter" => StringPart::FirstLetter,
                                    "before" | "after" => StringPart::Generated,
                                    _ => return invalid(),
                                },
                            };
                            input.expect_exhausted()?;
                            Ok(part)
                        })?,
                        "attr" => input.parse_nested_block(|input| {
                            let name = input.expect_ident()?.to_string();
                            input.expect_exhausted()?;
                            Ok(StringPart::Attr(name))
                        })?,
                        _ => return invalid(),
                    },
                    _ => return invalid(),
                });
            }
            if parts.is_empty() {
                return invalid();
            }
            strings.push((name, parts));
            if input.is_exhausted() {
                return Ok(StringSet(strings));
            }
        }
    }
}

/// The value of `quotes`: the pairs of quotation marks for the levels of nesting.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Quotes {
    /// The initial value: the marks that the language of the text calls for.
    #[default]
    Auto,
    None,
    Pairs(Vec<(String, String)>),
}

impl<'i> PropertyValue<'i> for Quotes {
    type Error = StyleParseError;

    fn from_css_property_value(input: &mut Parser<'i>) -> Result<Self, ParseError<Self::Error>> {
        if input
            .try_parse(|input| input.expect_ident_matching("auto"))
            .is_ok()
        {
            input.expect_exhausted()?;
            return Ok(Quotes::Auto);
        }
        if input
            .try_parse(|input| input.expect_ident_matching("none"))
            .is_ok()
        {
            input.expect_exhausted()?;
            return Ok(Quotes::None);
        }
        let mut pairs = vec![];
        while !input.is_exhausted() {
            let open = input.expect_string()?.to_string();
            let close = input.expect_string()?.to_string();
            pairs.push((open, close));
        }
        if pairs.is_empty() {
            return invalid();
        }
        Ok(Quotes::Pairs(pairs))
    }
}

impl Quotes {
    /// The marks for the given depth of nesting (0 is the outermost) of text in the language
    /// `lang` (a BCP 47 tag). The innermost pair repeats for deeper levels.
    pub fn marks(&self, depth: usize, lang: &str) -> Option<(String, String)> {
        match self {
            Quotes::None => None,
            Quotes::Pairs(pairs) => pairs.get(depth).or(pairs.last()).cloned(),
            Quotes::Auto => {
                let primary = lang
                    .split(['-', '_'])
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                // the outer and the inner pair of the language
                let ((open, close), (inner_open, inner_close)) = match primary.as_str() {
                    "de" | "cs" | "sk" | "sl" | "hr" | "et" | "lv" | "is" => {
                        (("\u{201e}", "\u{201c}"), ("\u{201a}", "\u{2018}"))
                    }
                    "fr" | "es" | "ca" | "pt" | "it" | "ru" | "uk" | "el" | "hy" | "bg" => {
                        (("\u{ab}", "\u{bb}"), ("\u{201c}", "\u{201d}"))
                    }
                    "sv" | "fi" => (("\u{201d}", "\u{201d}"), ("\u{2019}", "\u{2019}")),
                    "pl" | "nl" | "ro" | "hu" => (("\u{201e}", "\u{201d}"), ("\u{ab}", "\u{bb}")),
                    "ja" | "zh" => (("\u{300c}", "\u{300d}"), ("\u{300e}", "\u{300f}")),
                    _ => (("\u{201c}", "\u{201d}"), ("\u{2018}", "\u{2019}")),
                };
                let (open, close) = if depth % 2 == 0 {
                    (open, close)
                } else {
                    (inner_open, inner_close)
                };
                Some((open.to_owned(), close.to_owned()))
            }
        }
    }
}
