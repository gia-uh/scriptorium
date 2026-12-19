//! Counter styles (CSS Counter Styles 3): the `@counter-style` rule, the predefined styles, the
//! `symbols()` function and the algorithm that turns a counter value into text.
//!
//! The styles of `counter()`, `counters()`, `target-counter()` and `list-style-type` are
//! [`CounterStyleRef`]s, which are looked up in the [`CounterStyles`] of the document when a value
//! is written. The `@page` margin boxes have their own, smaller set (`parse::CounterStyle`).
//!
//! Not supported: `speak-as` (read and ignored), image symbols, and the Chinese, Japanese and
//! Korean formal and informal numerals (`japanese-informal`, `trad-chinese-formal`, ...), which
//! are written with an algorithm that `additive` cannot say for all numbers.

use super::parse::StyleParseError;
use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, Token, match_ignore_ascii_case,
};
use log::warn;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

type Text = Arc<str>;

/// The `system` of a counter style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum System {
    Cyclic,
    Numeric,
    Alphabetic,
    Symbolic,
    Additive,
    /// The value that the first symbol is for.
    Fixed(i64),
    /// The name of the style that this one extends.
    Extends(Text),
}

/// The descriptors of a counter style as they were written: `None` is a descriptor that the rule
/// does not have (a style that `extends` another takes it from there).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Descriptors {
    pub system: Option<System>,
    pub symbols: Option<Vec<Text>>,
    pub additive_symbols: Option<Vec<(i64, Text)>>,
    /// The text before and after the representation of a negative value.
    pub negative: Option<(Text, Text)>,
    pub prefix: Option<Text>,
    pub suffix: Option<Text>,
    /// Inclusive ranges, `None` for an end that is infinite. `None` for `auto`.
    pub range: Option<Vec<(Option<i64>, Option<i64>)>>,
    pub pad: Option<(usize, Text)>,
    pub fallback: Option<Text>,
}

/// A counter style as `counter()` and `list-style-type` name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CounterStyleRef {
    /// A name: of a `@counter-style` rule or of a predefined style. A name that no style has is
    /// `decimal`.
    Name(Text),
    /// `symbols()`.
    Symbols(Arc<Descriptors>),
}

impl CounterStyleRef {
    pub fn named(name: &str) -> Self {
        CounterStyleRef::Name(name.into())
    }

    pub fn decimal() -> Self {
        Self::named("decimal")
    }
}

/// The counter styles that `@counter-style` rules define, in the order of the rules.
#[derive(Debug, Clone, Default)]
pub struct CounterStyleRules(pub Vec<(Text, Descriptors)>);

/// A counter style with every descriptor known (what `extends` and the defaults fill in).
#[derive(Debug, Clone)]
struct Resolved {
    system: Basic,
    symbols: Vec<Text>,
    additive: Vec<(i64, Text)>,
    negative: (Text, Text),
    prefix: Text,
    suffix: Text,
    range: Vec<(Option<i64>, Option<i64>)>,
    pad: (usize, Text),
    fallback: Text,
}

#[derive(Debug, Clone, Copy)]
enum Basic {
    Cyclic,
    Numeric,
    Alphabetic,
    Symbolic,
    Additive,
    Fixed(i64),
}

/// The counter styles of a document: the ones of its `@counter-style` rules, and the predefined
/// ones. Shared by what writes counters, and equal only to itself.
#[derive(Debug, Default)]
pub struct CounterStyles {
    author: HashMap<Text, Descriptors>,
}

impl PartialEq for CounterStyles {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

/// A counter style together with the styles that it is looked up in.
#[derive(Debug, Clone)]
pub struct BoundStyle {
    pub style: CounterStyleRef,
    pub styles: Arc<CounterStyles>,
}

impl PartialEq for BoundStyle {
    fn eq(&self, other: &Self) -> bool {
        self.style == other.style && Arc::ptr_eq(&self.styles, &other.styles)
    }
}

impl BoundStyle {
    /// The representation of `value` (what `counter()` writes).
    pub fn format(&self, value: i64) -> String {
        self.styles.representation(&self.style, value)
    }
}

/// The depth that fallbacks and `extends` go to before they give up.
const MAX_DEPTH: usize = 12;

/// The names that an author cannot define again.
fn is_reserved(name: &str) -> bool {
    [
        "decimal",
        "disc",
        "circle",
        "square",
        "disclosure-open",
        "disclosure-closed",
        "none",
    ]
    .iter()
    .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

impl CounterStyles {
    pub fn new(rules: &CounterStyleRules) -> Self {
        // (a later rule of a name replaces the earlier ones)
        let author = rules.0.iter().cloned().collect();
        CounterStyles { author }
    }

    /// Whether a `@counter-style` rule defines the name (so it is not the predefined style).
    pub fn is_author_defined(&self, name: &str) -> bool {
        self.author.contains_key(name)
    }

    fn descriptors(&self, name: &str) -> Option<&Descriptors> {
        self.author
            .get(name)
            .or_else(|| predefined().get(name.to_ascii_lowercase().as_str()))
    }

    fn resolve_name(&self, name: &str, depth: usize) -> Resolved {
        match self.descriptors(name) {
            Some(descriptors) if depth < MAX_DEPTH => self.resolve(descriptors, depth),
            _ => self.resolve(&predefined()["decimal"], 0),
        }
    }

    fn resolve(&self, descriptors: &Descriptors, depth: usize) -> Resolved {
        let (basic, mut base) = match &descriptors.system {
            Some(System::Extends(target)) => {
                let resolved = self.resolve_name(target, depth + 1);
                (resolved.system, Some(resolved))
            }
            Some(System::Cyclic) => (Basic::Cyclic, None),
            Some(System::Numeric) => (Basic::Numeric, None),
            Some(System::Alphabetic) => (Basic::Alphabetic, None),
            Some(System::Symbolic) => (Basic::Symbolic, None),
            Some(System::Additive) => (Basic::Additive, None),
            Some(System::Fixed(first)) => (Basic::Fixed(*first), None),
            None => (Basic::Symbolic, None),
        };
        let range = match (&descriptors.range, &mut base) {
            (Some(range), _) => range.clone(),
            (None, Some(base)) => std::mem::take(&mut base.range),
            (None, None) => match basic {
                Basic::Cyclic | Basic::Numeric | Basic::Fixed(_) => vec![(None, None)],
                Basic::Alphabetic | Basic::Symbolic => vec![(Some(1), None)],
                Basic::Additive => vec![(Some(0), None)],
            },
        };
        let from_base = |pick: fn(&Resolved) -> Text, own: &Option<Text>, default: &str| -> Text {
            own.clone()
                .or_else(|| base.as_ref().map(pick))
                .unwrap_or_else(|| default.into())
        };
        Resolved {
            system: basic,
            symbols: descriptors
                .symbols
                .clone()
                .or_else(|| base.as_ref().map(|base| base.symbols.clone()))
                .unwrap_or_default(),
            additive: descriptors
                .additive_symbols
                .clone()
                .or_else(|| base.as_ref().map(|base| base.additive.clone()))
                .unwrap_or_default(),
            negative: descriptors
                .negative
                .clone()
                .or_else(|| base.as_ref().map(|base| base.negative.clone()))
                .unwrap_or_else(|| ("-".into(), "".into())),
            prefix: from_base(|base| base.prefix.clone(), &descriptors.prefix, ""),
            suffix: from_base(|base| base.suffix.clone(), &descriptors.suffix, ". "),
            range,
            pad: descriptors
                .pad
                .clone()
                .or_else(|| base.as_ref().map(|base| base.pad.clone()))
                .unwrap_or((0, "".into())),
            fallback: from_base(
                |base| base.fallback.clone(),
                &descriptors.fallback,
                "decimal",
            ),
        }
    }

    fn resolve_ref(&self, style: &CounterStyleRef) -> Resolved {
        match style {
            CounterStyleRef::Name(name) => self.resolve_name(name, 0),
            CounterStyleRef::Symbols(descriptors) => self.resolve(descriptors, 0),
        }
    }

    /// The text of `value` in the style, without its prefix and suffix: what `counter()` gives.
    pub fn representation(&self, style: &CounterStyleRef, value: i64) -> String {
        self.represent(&self.resolve_ref(style), value, 0)
    }

    /// The text of the marker of a list item: the representation with the prefix before it and
    /// the suffix after it. White space at the end is dropped: the layout of the marker adds the
    /// space between it and the item.
    pub fn marker(&self, style: &CounterStyleRef, value: i64) -> String {
        let resolved = self.resolve_ref(style);
        let text = format!(
            "{}{}{}",
            resolved.prefix,
            self.represent(&resolved, value, 0),
            resolved.suffix
        );
        text.trim_end().to_owned()
    }

    fn represent(&self, style: &Resolved, value: i64, depth: usize) -> String {
        let in_range = style.range.iter().any(|&(low, high)| {
            low.is_none_or(|low| value >= low) && high.is_none_or(|high| value <= high)
        });
        if in_range && let Some(text) = initial(style, value) {
            return text;
        }
        if depth >= MAX_DEPTH {
            return value.to_string();
        }
        let fallback = self.resolve_name(&style.fallback, 0);
        self.represent(&fallback, value, depth + 1)
    }
}

/// The representation of a value in a style that has no fallback (CSS Counter Styles 3, § 3.1):
/// `None` where the style cannot write it.
fn initial(style: &Resolved, value: i64) -> Option<String> {
    let symbols = &style.symbols;
    let magnitude = value.unsigned_abs();
    let negative = value < 0;
    let (text, signed) = match style.system {
        Basic::Cyclic => {
            if symbols.is_empty() {
                return None;
            }
            let index = (value - 1).rem_euclid(symbols.len() as i64) as usize;
            (symbols[index].to_string(), false)
        }
        Basic::Fixed(first) => {
            let index = value.checked_sub(first).filter(|&index| index >= 0)?;
            (
                symbols.get(usize::try_from(index).ok()?)?.to_string(),
                false,
            )
        }
        Basic::Numeric => {
            if symbols.len() < 2 {
                return None;
            }
            let base = symbols.len() as u64;
            let mut digits = vec![];
            let mut rest = magnitude;
            loop {
                digits.push(symbols[(rest % base) as usize].as_ref());
                rest /= base;
                if rest == 0 {
                    break;
                }
            }
            digits.reverse();
            (digits.concat(), true)
        }
        Basic::Alphabetic => {
            if symbols.len() < 2 || magnitude == 0 {
                return None;
            }
            let base = symbols.len() as u64;
            let mut digits = vec![];
            let mut rest = magnitude;
            while rest > 0 {
                rest -= 1;
                digits.push(symbols[(rest % base) as usize].as_ref());
                rest /= base;
            }
            digits.reverse();
            (digits.concat(), true)
        }
        Basic::Symbolic => {
            if symbols.is_empty() || magnitude == 0 {
                return None;
            }
            let base = symbols.len() as u64;
            let symbol = &symbols[((magnitude - 1) % base) as usize];
            let count = (magnitude - 1) / base + 1;
            // (a count that no page could hold is not written)
            if count > 10_000 {
                return None;
            }
            (symbol.repeat(count as usize), true)
        }
        Basic::Additive => {
            if magnitude == 0 {
                let zero = style.additive.iter().find(|(weight, _)| *weight == 0)?;
                (zero.1.to_string(), true)
            } else {
                let mut rest = magnitude;
                let mut text = String::new();
                for (weight, symbol) in &style.additive {
                    let Some(weight) = u64::try_from(*weight).ok().filter(|&weight| weight > 0)
                    else {
                        continue;
                    };
                    if weight <= rest {
                        let count = rest / weight;
                        if text.len() as u64 + count * symbol.len() as u64 > 100_000 {
                            return None;
                        }
                        text.push_str(&symbol.repeat(count as usize));
                        rest -= count * weight;
                    }
                }
                if rest != 0 {
                    return None;
                }
                (text, true)
            }
        }
    };
    let mut text = text;
    let length = text.chars().count();
    if style.pad.0 > length && !style.pad.1.is_empty() {
        text.insert_str(0, &style.pad.1.repeat(style.pad.0 - length));
    }
    if signed && negative {
        text = format!("{}{}{}", style.negative.0, text, style.negative.1);
    }
    Some(text)
}

// ---------------------------------------------------------------------------------------------
// The predefined styles

fn text(string: &str) -> Text {
    string.into()
}

fn symbols_of(string: &str) -> Vec<Text> {
    string.chars().map(|ch| ch.to_string().into()).collect()
}

fn base(system: System, symbols: Vec<Text>) -> Descriptors {
    Descriptors {
        system: Some(system),
        symbols: Some(symbols),
        ..Default::default()
    }
}

fn numeric(zero: char) -> Descriptors {
    let digits: String = (0..10)
        .filter_map(|digit| char::from_u32(zero as u32 + digit))
        .collect();
    base(System::Numeric, symbols_of(&digits))
}

fn additive(table: &[(i64, &str)]) -> Vec<(i64, Text)> {
    table
        .iter()
        .map(|&(weight, symbol)| (weight, text(symbol)))
        .collect()
}

fn additive_style(table: &[(i64, &str)], range: (i64, i64)) -> Descriptors {
    Descriptors {
        system: Some(System::Additive),
        additive_symbols: Some(additive(table)),
        range: Some(vec![(Some(range.0), Some(range.1))]),
        ..Default::default()
    }
}

fn bullet(symbol: &str) -> Descriptors {
    Descriptors {
        suffix: Some(text(" ")),
        ..base(System::Cyclic, vec![text(symbol)])
    }
}

fn predefined() -> &'static HashMap<&'static str, Descriptors> {
    static PREDEFINED: OnceLock<HashMap<&'static str, Descriptors>> = OnceLock::new();
    PREDEFINED.get_or_init(build_predefined)
}

fn build_predefined() -> HashMap<&'static str, Descriptors> {
    let mut styles: HashMap<&'static str, Descriptors> = HashMap::new();
    styles.insert(
        "none",
        Descriptors {
            suffix: Some(text("")),
            ..base(System::Cyclic, vec![text("")])
        },
    );
    styles.insert("decimal", numeric('0'));
    styles.insert(
        "decimal-leading-zero",
        Descriptors {
            pad: Some((2, text("0"))),
            ..numeric('0')
        },
    );
    // bullets (the glyphs that every font has, rather than the ones that the specification names)
    styles.insert("disc", bullet("\u{2022}"));
    styles.insert("circle", bullet("\u{25E6}"));
    styles.insert("square", bullet("\u{25AA}"));
    styles.insert("disclosure-open", bullet("\u{25BE}"));
    styles.insert("disclosure-closed", bullet("\u{25B8}"));

    let roman = |upper: bool| {
        let table = [
            (1000, "m"),
            (900, "cm"),
            (500, "d"),
            (400, "cd"),
            (100, "c"),
            (90, "xc"),
            (50, "l"),
            (40, "xl"),
            (10, "x"),
            (9, "ix"),
            (5, "v"),
            (4, "iv"),
            (1, "i"),
        ];
        let table: Vec<(i64, String)> = table
            .iter()
            .map(|&(weight, symbol)| {
                (
                    weight,
                    if upper {
                        symbol.to_uppercase()
                    } else {
                        symbol.to_owned()
                    },
                )
            })
            .collect();
        let table: Vec<(i64, &str)> = table
            .iter()
            .map(|(weight, symbol)| (*weight, symbol.as_str()))
            .collect();
        additive_style(&table, (1, 3999))
    };
    styles.insert("lower-roman", roman(false));
    styles.insert("upper-roman", roman(true));

    let lower = base(System::Alphabetic, symbols_of("abcdefghijklmnopqrstuvwxyz"));
    let upper = base(System::Alphabetic, symbols_of("ABCDEFGHIJKLMNOPQRSTUVWXYZ"));
    styles.insert("lower-alpha", lower.clone());
    styles.insert("lower-latin", lower);
    styles.insert("upper-alpha", upper.clone());
    styles.insert("upper-latin", upper);
    styles.insert(
        "lower-greek",
        base(System::Alphabetic, symbols_of("αβγδεζηθικλμνξοπρστυφχψω")),
    );

    styles.insert(
        "georgian",
        additive_style(
            &[
                (10000, "ჵ"),
                (9000, "ჰ"),
                (8000, "ჯ"),
                (7000, "ჴ"),
                (6000, "ხ"),
                (5000, "ჭ"),
                (4000, "წ"),
                (3000, "ძ"),
                (2000, "ც"),
                (1000, "ჩ"),
                (900, "შ"),
                (800, "ყ"),
                (700, "ღ"),
                (600, "ქ"),
                (500, "ფ"),
                (400, "ჳ"),
                (300, "ტ"),
                (200, "ს"),
                (100, "რ"),
                (90, "ჟ"),
                (80, "პ"),
                (70, "ო"),
                (60, "ჲ"),
                (50, "ნ"),
                (40, "მ"),
                (30, "ლ"),
                (20, "კ"),
                (10, "ი"),
                (9, "თ"),
                (8, "ჱ"),
                (7, "ზ"),
                (6, "ვ"),
                (5, "ე"),
                (4, "დ"),
                (3, "გ"),
                (2, "ბ"),
                (1, "ა"),
            ],
            (1, 19999),
        ),
    );
    let armenian = [
        (9000, "Ք"),
        (8000, "Փ"),
        (7000, "Ւ"),
        (6000, "Ց"),
        (5000, "Ր"),
        (4000, "Տ"),
        (3000, "Վ"),
        (2000, "Ս"),
        (1000, "Ռ"),
        (900, "Ջ"),
        (800, "Պ"),
        (700, "Չ"),
        (600, "Ո"),
        (500, "Շ"),
        (400, "Ն"),
        (300, "Յ"),
        (200, "Մ"),
        (100, "Ճ"),
        (90, "Ղ"),
        (80, "Ձ"),
        (70, "Հ"),
        (60, "Կ"),
        (50, "Ծ"),
        (40, "Խ"),
        (30, "Լ"),
        (20, "Ի"),
        (10, "Ժ"),
        (9, "Թ"),
        (8, "Ը"),
        (7, "Է"),
        (6, "Զ"),
        (5, "Ե"),
        (4, "Դ"),
        (3, "Գ"),
        (2, "Բ"),
        (1, "Ա"),
    ];
    styles.insert("upper-armenian", additive_style(&armenian, (1, 9999)));
    let lower_armenian: Vec<(i64, String)> = armenian
        .iter()
        .map(|&(weight, symbol)| (weight, symbol.to_lowercase()))
        .collect();
    let lower_armenian: Vec<(i64, &str)> = lower_armenian
        .iter()
        .map(|(weight, symbol)| (*weight, symbol.as_str()))
        .collect();
    styles.insert("lower-armenian", additive_style(&lower_armenian, (1, 9999)));
    styles.insert("armenian", additive_style(&armenian, (1, 9999)));
    styles.insert(
        "hebrew",
        additive_style(
            &[
                (10000, "י׳"),
                (9000, "ט׳"),
                (8000, "ח׳"),
                (7000, "ז׳"),
                (6000, "ו׳"),
                (5000, "ה׳"),
                (4000, "ד׳"),
                (3000, "ג׳"),
                (2000, "ב׳"),
                (1000, "א׳"),
                (400, "ת"),
                (300, "ש"),
                (200, "ר"),
                (100, "ק"),
                (90, "צ"),
                (80, "פ"),
                (70, "ע"),
                (60, "ס"),
                (50, "נ"),
                (40, "מ"),
                (30, "ל"),
                (20, "כ"),
                (19, "יט"),
                (18, "יח"),
                (17, "יז"),
                (16, "טז"),
                (15, "טו"),
                (10, "י"),
                (9, "ט"),
                (8, "ח"),
                (7, "ז"),
                (6, "ו"),
                (5, "ה"),
                (4, "ד"),
                (3, "ג"),
                (2, "ב"),
                (1, "א"),
            ],
            (1, 10999),
        ),
    );

    // the numerals of other scripts, which count in the decimal system
    for (name, zero) in [
        ("arabic-indic", '\u{660}'),
        ("persian", '\u{6F0}'),
        ("devanagari", '\u{966}'),
        ("bengali", '\u{9E6}'),
        ("gurmukhi", '\u{A66}'),
        ("gujarati", '\u{AE6}'),
        ("oriya", '\u{B66}'),
        ("tamil", '\u{BE6}'),
        ("telugu", '\u{C66}'),
        ("kannada", '\u{CE6}'),
        ("malayalam", '\u{D66}'),
        ("thai", '\u{E50}'),
        ("lao", '\u{ED0}'),
        ("tibetan", '\u{F20}'),
        ("myanmar", '\u{1040}'),
        ("khmer", '\u{17E0}'),
        ("mongolian", '\u{1810}'),
    ] {
        styles.insert(name, numeric(zero));
    }

    // East Asian styles that are written with a list of characters
    let cjk_suffix = |descriptors: Descriptors| Descriptors {
        suffix: Some(text("、")),
        ..descriptors
    };
    styles.insert(
        "cjk-decimal",
        cjk_suffix(Descriptors {
            range: Some(vec![(Some(0), None)]),
            ..base(System::Numeric, symbols_of("〇一二三四五六七八九"))
        }),
    );
    styles.insert(
        "cjk-earthly-branch",
        cjk_suffix(base(
            System::Alphabetic,
            symbols_of("子丑寅卯辰巳午未申酉戌亥"),
        )),
    );
    styles.insert(
        "cjk-heavenly-stem",
        cjk_suffix(base(System::Alphabetic, symbols_of("甲乙丙丁戊己庚辛壬癸"))),
    );
    styles.insert(
        "hiragana",
        cjk_suffix(base(System::Alphabetic, symbols_of("あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわゐゑをん"))),
    );
    styles.insert(
        "katakana",
        cjk_suffix(base(System::Alphabetic, symbols_of("アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヰヱヲン"))),
    );
    styles.insert(
        "hiragana-iroha",
        cjk_suffix(base(System::Alphabetic, symbols_of("いろはにほへとちりぬるをわかよたれそつねならむうゐのおくやまけふこえてあさきゆめみしゑひもせす"))),
    );
    styles.insert(
        "katakana-iroha",
        cjk_suffix(base(System::Alphabetic, symbols_of("イロハニホヘトチリヌルヲワカヨタレソツネナラムウヰノオクヤマケフコエテアサキユメミシヱヒモセス"))),
    );
    styles
}

// ---------------------------------------------------------------------------------------------
// Parsing

fn invalid() -> ParseError<StyleParseError> {
    ParseError::custom(StyleParseError::InvalidValue)
}

/// `<counter-style-name>`: an identifier that is not `none` or one of the keywords of CSS.
pub fn parse_name<'i>(input: &mut Parser<'i>) -> Result<Text, ParseError<StyleParseError>> {
    let ident = input.expect_ident()?.clone();
    match_ignore_ascii_case! { &ident,
        "none" | "inherit" | "initial" | "unset" | "default" | "revert" | "revert-layer" => Err(invalid()),
        _ => Ok(ident.as_ref().into()),
    }
}

/// `<counter-style>`: a name or `symbols()`.
pub fn parse_style<'i>(
    input: &mut Parser<'i>,
) -> Result<CounterStyleRef, ParseError<StyleParseError>> {
    if let Ok(descriptors) = input.try_parse(parse_symbols_function) {
        return Ok(CounterStyleRef::Symbols(Arc::new(descriptors)));
    }
    parse_name(input).map(CounterStyleRef::Name)
}

/// `symbols( <symbols-type>? [ <string> | <image> ]+ )`
fn parse_symbols_function<'i>(
    input: &mut Parser<'i>,
) -> Result<Descriptors, ParseError<StyleParseError>> {
    input.expect_function_matching("symbols")?;
    input.parse_nested_block(|input| {
        let system = input
            .try_parse(|input| {
                let ident = input.expect_ident()?.clone();
                match_ignore_ascii_case! { &ident,
                    "cyclic" => Ok(System::Cyclic),
                    "numeric" => Ok(System::Numeric),
                    "alphabetic" => Ok(System::Alphabetic),
                    "symbolic" => Ok(System::Symbolic),
                    "fixed" => Ok(System::Fixed(1)),
                    _ => Err(input.new_error_for_next_token::<StyleParseError>()),
                }
            })
            .unwrap_or(System::Symbolic);
        let mut symbols = vec![];
        while let Ok(string) = input.try_parse(|input| {
            input
                .expect_string()
                .map(|string| Text::from(string.as_ref()))
        }) {
            symbols.push(string);
        }
        input.expect_exhausted()?;
        if !symbols_fit(&system, symbols.len()) {
            return Err(invalid());
        }
        // (the markers of `symbols()` have no suffix of their own: CSS Counter Styles 3, § 3.2)
        Ok(Descriptors {
            system: Some(system),
            symbols: Some(symbols),
            suffix: Some(text(" ")),
            ..Default::default()
        })
    })
}

/// Whether a style of the system can have this many symbols.
fn symbols_fit(system: &System, count: usize) -> bool {
    match system {
        System::Numeric | System::Alphabetic => count >= 2,
        System::Cyclic | System::Symbolic | System::Fixed(_) => count >= 1,
        System::Additive | System::Extends(_) => true,
    }
}

/// A `<symbol>`: a string or an identifier.
fn parse_symbol<'i>(input: &mut Parser<'i>) -> Result<Text, ParseError<StyleParseError>> {
    match input.next()?.clone() {
        Token::QuotedString(string) => Ok(string.as_ref().into()),
        Token::Ident(ident) => Ok(ident.as_ref().into()),
        _ => Err(invalid()),
    }
}

fn parse_integer<'i>(input: &mut Parser<'i>) -> Result<i64, ParseError<StyleParseError>> {
    Ok(i64::from(input.expect_integer()?))
}

enum Descriptor {
    System(System),
    Symbols(Vec<Text>),
    Additive(Vec<(i64, Text)>),
    Negative(Text, Text),
    Prefix(Text),
    Suffix(Text),
    Range(Option<Vec<(Option<i64>, Option<i64>)>>),
    Pad(usize, Text),
    Fallback(Text),
    Ignored,
}

struct DescriptorParser;

impl<'i> DeclarationParser<'i> for DescriptorParser {
    type Declaration = Descriptor;
    type Error = StyleParseError;

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<Descriptor, ParseError<StyleParseError>> {
        let descriptor = match_ignore_ascii_case! { &name,
            "system" => {
                let ident = input.expect_ident()?.clone();
                Descriptor::System(match_ignore_ascii_case! { &ident,
                    "cyclic" => System::Cyclic,
                    "numeric" => System::Numeric,
                    "alphabetic" => System::Alphabetic,
                    "symbolic" => System::Symbolic,
                    "additive" => System::Additive,
                    "fixed" => System::Fixed(input.try_parse(parse_integer).unwrap_or(1)),
                    "extends" => System::Extends(parse_name(input)?),
                    _ => return Err(invalid()),
                })
            },
            "symbols" => {
                let mut symbols = vec![];
                while !input.is_exhausted() {
                    symbols.push(parse_symbol(input)?);
                }
                if symbols.is_empty() {
                    return Err(invalid());
                }
                Descriptor::Symbols(symbols)
            },
            "additive-symbols" => {
                let tuples = input.parse_comma_separated(|input| {
                    // the weight and the symbol, in either order
                    if let Ok(weight) = input.try_parse(parse_integer) {
                        let symbol = parse_symbol(input)?;
                        Ok((weight, symbol))
                    } else {
                        let symbol = parse_symbol(input)?;
                        let weight = parse_integer(input)?;
                        Ok((weight, symbol))
                    }
                })?;
                // the weights are not negative and strictly decrease
                if tuples.iter().any(|(weight, _)| *weight < 0) || tuples.windows(2).any(|pair| pair[0].0 <= pair[1].0) {
                    return Err(invalid());
                }
                Descriptor::Additive(tuples)
            },
            "negative" => {
                let first = parse_symbol(input)?;
                let second = input.try_parse(parse_symbol).unwrap_or_else(|_| text(""));
                Descriptor::Negative(first, second)
            },
            "prefix" => Descriptor::Prefix(parse_symbol(input)?),
            "suffix" => Descriptor::Suffix(parse_symbol(input)?),
            "range" => {
                if input.try_parse(|input| input.expect_ident_matching("auto")).is_ok() {
                    Descriptor::Range(None)
                } else {
                    let bound = |input: &mut Parser<'i>| -> Result<Option<i64>, ParseError<StyleParseError>> {
                        if input.try_parse(|input| input.expect_ident_matching("infinite")).is_ok() {
                            Ok(None)
                        } else {
                            parse_integer(input).map(Some)
                        }
                    };
                    let ranges = input.parse_comma_separated(|input| {
                        let low = bound(input)?;
                        let high = bound(input)?;
                        // a range that has no value is invalid
                        match (low, high) {
                            (Some(low), Some(high)) if low > high => Err(invalid()),
                            (None, Some(_)) | (Some(_), None) | (None, None) | (Some(_), Some(_)) => Ok((low, high)),
                        }
                    })?;
                    Descriptor::Range(Some(ranges))
                }
            },
            "pad" => {
                let (length, symbol) = if let Ok(length) = input.try_parse(parse_integer) {
                    (length, parse_symbol(input)?)
                } else {
                    let symbol = parse_symbol(input)?;
                    (parse_integer(input)?, symbol)
                };
                if length < 0 {
                    return Err(invalid());
                }
                Descriptor::Pad(length.min(1000) as usize, symbol)
            },
            "fallback" => Descriptor::Fallback(parse_name(input)?),
            "speak-as" => {
                while input.next().is_ok() {}
                Descriptor::Ignored
            },
            _ => return Err(invalid()),
        };
        input.expect_exhausted()?;
        Ok(descriptor)
    }
}

impl<'i> AtRuleParser<'i> for DescriptorParser {
    type Prelude = ();
    type AtRule = Descriptor;
    type Error = StyleParseError;
}

impl<'i> QualifiedRuleParser<'i> for DescriptorParser {
    type Prelude = ();
    type QualifiedRule = Descriptor;
    type Error = StyleParseError;
}

impl<'i> RuleBodyItemParser<'i, Descriptor, StyleParseError> for DescriptorParser {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

/// The name of a `@counter-style` rule (its prelude).
pub fn parse_rule_name<'i>(input: &mut Parser<'i>) -> Result<Text, ParseError<StyleParseError>> {
    let name = parse_name(input)?;
    input.expect_exhausted()?;
    if is_reserved(&name) {
        return Err(invalid());
    }
    Ok(name)
}

/// The descriptors in the block of a `@counter-style` rule. `None` if the rule is invalid: the
/// symbols that its system needs are missing.
pub fn parse_rule_body(input: &mut Parser) -> Option<Descriptors> {
    let mut descriptors = Descriptors::default();
    for item in RuleBodyParser::new(input, &mut DescriptorParser) {
        match item {
            Ok(Descriptor::System(system)) => descriptors.system = Some(system),
            Ok(Descriptor::Symbols(symbols)) => descriptors.symbols = Some(symbols),
            Ok(Descriptor::Additive(symbols)) => descriptors.additive_symbols = Some(symbols),
            Ok(Descriptor::Negative(before, after)) => descriptors.negative = Some((before, after)),
            Ok(Descriptor::Prefix(prefix)) => descriptors.prefix = Some(prefix),
            Ok(Descriptor::Suffix(suffix)) => descriptors.suffix = Some(suffix),
            Ok(Descriptor::Range(range)) => descriptors.range = range,
            Ok(Descriptor::Pad(length, symbol)) => descriptors.pad = Some((length, symbol)),
            Ok(Descriptor::Fallback(name)) => descriptors.fallback = Some(name),
            Ok(Descriptor::Ignored) => {}
            Err((error, text, _location)) => warn!(
                "Could not parse @counter-style descriptor {:?}: {:?}",
                text, error
            ),
        }
    }
    let valid = match &descriptors.system {
        None => descriptors
            .symbols
            .as_ref()
            .is_some_and(|symbols| !symbols.is_empty()),
        Some(System::Additive) => descriptors
            .additive_symbols
            .as_ref()
            .is_some_and(|symbols| !symbols.is_empty()),
        Some(System::Extends(_)) => true,
        Some(system) => descriptors
            .symbols
            .as_ref()
            .is_some_and(|symbols| symbols_fit(system, symbols.len())),
    };
    if !valid {
        warn!("Ignoring a @counter-style rule without the symbols that its system needs");
        return None;
    }
    Some(descriptors)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styles(css: &str) -> CounterStyles {
        let mut parser = Parser::new(css);
        let descriptors = parse_rule_body(&mut parser).expect("a valid rule");
        let mut rules = CounterStyleRules::default();
        rules.0.push(("test".into(), descriptors));
        CounterStyles::new(&rules)
    }

    fn rep(styles: &CounterStyles, name: &str, value: i64) -> String {
        styles.representation(&CounterStyleRef::named(name), value)
    }

    #[test]
    fn predefined_styles() {
        let none = CounterStyles::default();
        assert_eq!(rep(&none, "decimal", -12), "-12");
        assert_eq!(rep(&none, "decimal-leading-zero", 7), "07");
        assert_eq!(rep(&none, "decimal-leading-zero", -7), "-07");
        assert_eq!(rep(&none, "lower-roman", 1994), "mcmxciv");
        assert_eq!(rep(&none, "UPPER-ROMAN", 14), "XIV");
        assert_eq!(rep(&none, "lower-roman", 4000), "4000");
        assert_eq!(rep(&none, "lower-alpha", 28), "ab");
        assert_eq!(rep(&none, "lower-alpha", 0), "0");
        assert_eq!(rep(&none, "lower-greek", 25), "αα");
        assert_eq!(rep(&none, "georgian", 19999), "ჵჰშჟთ");
        assert_eq!(rep(&none, "georgian", 20000), "20000");
        assert_eq!(rep(&none, "armenian", 1), "Ա");
        assert_eq!(rep(&none, "lower-armenian", 1), "ա");
        assert_eq!(rep(&none, "hebrew", 15), "טו");
        assert_eq!(rep(&none, "hebrew", 1000), "א׳");
        assert_eq!(rep(&none, "thai", 2024), "๒๐๒๔");
        assert_eq!(rep(&none, "devanagari", 10), "१०");
        assert_eq!(rep(&none, "cjk-decimal", 105), "一〇五");
        assert_eq!(rep(&none, "hiragana", 1), "あ");
        assert_eq!(rep(&none, "hiragana", 48), "ん");
        assert_eq!(rep(&none, "hiragana", 49), "ああ");
        assert_eq!(rep(&none, "disc", 3), "\u{2022}");
        assert_eq!(rep(&none, "none", 3), "");
        assert_eq!(rep(&none, "no-such-style", 3), "3");
    }

    #[test]
    fn markers_have_prefix_and_suffix() {
        let none = CounterStyles::default();
        let marker = |name, value| none.marker(&CounterStyleRef::named(name), value);
        assert_eq!(marker("decimal", 3), "3.");
        assert_eq!(marker("disc", 3), "\u{2022}");
        assert_eq!(marker("lower-alpha", 0), "0.");
        assert_eq!(marker("cjk-decimal", 12), "一二、");
    }

    #[test]
    fn systems() {
        let cyclic = styles("system: cyclic; symbols: 'a' 'b' 'c'");
        assert_eq!(rep(&cyclic, "test", 1), "a");
        assert_eq!(rep(&cyclic, "test", 4), "a");
        assert_eq!(rep(&cyclic, "test", 0), "c");
        assert_eq!(rep(&cyclic, "test", -1), "b");
        let fixed = styles("system: fixed 5; symbols: 'a' 'b'");
        assert_eq!(rep(&fixed, "test", 5), "a");
        assert_eq!(rep(&fixed, "test", 6), "b");
        assert_eq!(rep(&fixed, "test", 7), "7");
        let symbolic = styles("system: symbolic; symbols: '*' '†'");
        assert_eq!(rep(&symbolic, "test", 1), "*");
        assert_eq!(rep(&symbolic, "test", 2), "†");
        assert_eq!(rep(&symbolic, "test", 3), "**");
        assert_eq!(rep(&symbolic, "test", 0), "0");
        let alphabetic = styles("system: alphabetic; symbols: 'x' 'y'");
        assert_eq!(rep(&alphabetic, "test", 3), "xx");
        assert_eq!(rep(&alphabetic, "test", 5), "yx");
        assert_eq!(rep(&alphabetic, "test", 6), "yy");
        let numeric = styles("system: numeric; symbols: '0' '1'; negative: '(' ')'");
        assert_eq!(rep(&numeric, "test", 5), "101");
        assert_eq!(rep(&numeric, "test", -5), "(101)");
        assert_eq!(rep(&numeric, "test", 0), "0");
        let additive = styles("system: additive; additive-symbols: 5 'V', 1 'I', 0 'N'");
        assert_eq!(rep(&additive, "test", 7), "VII");
        assert_eq!(rep(&additive, "test", 0), "N");
        // (a style that cannot write a value falls back)
        let partial = styles("system: additive; additive-symbols: 5 'V'");
        assert_eq!(rep(&partial, "test", 7), "7");
    }

    #[test]
    fn descriptors() {
        let padded =
            styles("system: numeric; symbols: '0' '1' '2' '3' '4' '5' '6' '7' '8' '9'; pad: 4 '.'");
        assert_eq!(rep(&padded, "test", 42), "..42");
        let ranged = styles("system: cyclic; symbols: 'x'; range: 2 4; fallback: upper-roman");
        assert_eq!(rep(&ranged, "test", 3), "x");
        assert_eq!(rep(&ranged, "test", 5), "V");
        let extending = styles("system: extends decimal; suffix: ') '; prefix: '('");
        assert_eq!(rep(&extending, "test", 12), "12");
        assert_eq!(
            extending.marker(&CounterStyleRef::named("test"), 12),
            "(12)"
        );
        let infinite = styles("system: cyclic; symbols: 'x'; range: infinite 0");
        assert_eq!(rep(&infinite, "test", -3), "x");
        assert_eq!(rep(&infinite, "test", 3), "3");
    }

    #[test]
    fn invalid_rules_and_loops() {
        let parse = |css: &str| {
            let mut parser = Parser::new(css);
            parse_rule_body(&mut parser)
        };
        assert!(parse("system: cyclic").is_none());
        assert!(parse("system: numeric; symbols: 'a'").is_none());
        assert!(parse("system: additive; additive-symbols: 1 'a', 5 'b'").is_none());
        assert!(parse("symbols: 'a'").is_some());
        // styles that extend each other, or that fall back to each other, end
        let mut rules = CounterStyleRules::default();
        rules.0.push((
            "a".into(),
            Descriptors {
                system: Some(System::Extends("b".into())),
                ..Default::default()
            },
        ));
        rules.0.push((
            "b".into(),
            Descriptors {
                system: Some(System::Extends("a".into())),
                ..Default::default()
            },
        ));
        rules.0.push((
            "c".into(),
            Descriptors {
                fallback: Some("c".into()),
                range: Some(vec![(Some(1), Some(1))]),
                ..base(System::Cyclic, vec!["x".into()])
            },
        ));
        let styles = CounterStyles::new(&rules);
        assert_eq!(rep(&styles, "a", 4), "4");
        assert_eq!(rep(&styles, "c", 5), "5");
    }

    #[test]
    fn the_symbols_function() {
        let mut parser = Parser::new("symbols(cyclic '*' '+')");
        let style = parse_style(&mut parser).unwrap();
        let none = CounterStyles::default();
        assert_eq!(none.representation(&style, 2), "+");
        assert_eq!(none.marker(&style, 3), "*");
        assert!(parse_style(&mut Parser::new("symbols(numeric 'a')")).is_err());
    }
}
