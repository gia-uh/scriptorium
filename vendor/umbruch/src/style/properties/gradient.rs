//! CSS gradients: `linear-gradient()`, `radial-gradient()` and `conic-gradient()` with their
//! `repeating-` variants, as images of `background-image`.
//!
//! A gradient goes through three stages. The parsed gradient (`Gradient<QuantityOrPercentage,
//! Color>`) keeps lengths as written. The computed gradient has its lengths in pixels
//! (`Gradient<LengthPercentage, Color>`), and once `currentcolor` is known also real colours
//! (`Gradient<LengthPercentage, PaintColor>`). Percentages need the size of the box, so the last step
//! is [`Gradient::resolve`], which produces the geometry and the colour stops in the space of
//! the page.
//!
//! https://www.w3.org/TR/css-images-3/#gradients and
//! https://www.w3.org/TR/css-images-4/#conic-gradients
//!
//! Not supported: colour hints (a bare percentage between two stops), `<position>` with four
//! values (`right 10px bottom 5px`), and interpolation in colour spaces other than sRGB.

use cssparser::{ParseError, Parser, Token, match_ignore_ascii_case};
use cssparser_color::Color;

use super::background::{
    LayerStyle, Repeat, SpecifiedPosition, SpecifiedSize, parse_position_and_size,
};
pub use super::color_mix::Interpolation;
use super::color_mix::parse_interpolation;
use super::computed::{ComputedValues, LengthPercentage, PaintColor, PixelLength, SrgbColor};
use super::specified::{
    CommaSeparated, ComputedValue, Percentage, PropertyValue, QuantityOrPercentage,
};
use crate::style::parse::StyleParseError;

type ParseResult<T> = Result<T, ParseError<StyleParseError>>;

/// A value of `background-image`.
#[derive(Debug, Clone, PartialEq)]
pub enum Image<L, C> {
    None,
    Gradient(Gradient<L, C>),
    /// `url()`: a file or a `data:` URI.
    Url(UrlImage),
}

/// The image that a `url()` refers to. It is read when it is first painted; the copies of the
/// value (the style of an element is shared by many boxes) share what was read.
#[derive(Clone)]
pub struct UrlImage {
    href: String,
    sheet_dir: Option<std::path::PathBuf>,
    document_dir: Option<std::path::PathBuf>,
    loaded: std::sync::Arc<std::sync::OnceLock<Option<std::sync::Arc<crate::image::LoadedImage>>>>,
}

impl UrlImage {
    /// The image at `href`, relative to the style sheet that is being parsed.
    pub fn new(href: &str) -> Self {
        let context = crate::style::url_context::current();
        UrlImage {
            href: href.to_owned(),
            sheet_dir: context.sheet_dir,
            document_dir: context.document_dir,
            loaded: Default::default(),
        }
    }

    /// The image, or `None` if it cannot be read (which is logged once).
    pub fn load(&self) -> Option<&std::sync::Arc<crate::image::LoadedImage>> {
        self.loaded
            .get_or_init(|| {
                let dot = std::path::Path::new(".");
                let document = self.document_dir.as_deref().unwrap_or(dot);
                let sheet = self.sheet_dir.as_deref().unwrap_or(document);
                // text in an SVG image is set in the fonts of the system and the built-in ones
                // (not those of the `@font-face` rules of the document, which are not known here)
                let fonts = crate::layout::text::font::FontContext::system();
                match crate::image::load_relative(&self.href, sheet, document, &fonts) {
                    Ok(image) => Some(std::sync::Arc::new(image)),
                    Err(error) => {
                        log::warn!("Cannot load the image `{}`: {}", self.href, error);
                        None
                    }
                }
            })
            .as_ref()
    }
}

impl PartialEq for UrlImage {
    fn eq(&self, other: &Self) -> bool {
        self.href == other.href
            && self.sheet_dir == other.sheet_dir
            && self.document_dir == other.document_dir
    }
}

impl std::fmt::Debug for UrlImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "url({:?})", self.href)
    }
}

/// A gradient with lengths of type `L` and colours of type `C`.
#[derive(Debug, Clone, PartialEq)]
pub struct Gradient<L, C> {
    pub kind: GradientKind<L>,
    pub repeating: bool,
    /// The colour space the colours between the stops are interpolated in (`in oklab`).
    pub interpolation: Interpolation,
    /// At least two stops.
    pub stops: Vec<Stop<L, C>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GradientKind<L> {
    Linear(LinearDirection),
    Radial(Radial<L>),
    Conic(Conic<L>),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

/// The direction of a linear gradient.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum LinearDirection {
    /// In degrees, clockwise from pointing up (`to top`).
    Angle(f32),
    /// `to top`, `to right`, ...
    Side(Side),
    /// `to top right`, ... The direction depends on the aspect ratio of the box such that the
    /// 50% line goes through the two other corners.
    Corner { horizontal: Side, vertical: Side },
}

impl Default for LinearDirection {
    fn default() -> Self {
        LinearDirection::Side(Side::Bottom)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Extent {
    ClosestSide,
    ClosestCorner,
    FarthestSide,
    FarthestCorner,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RadialSize<L> {
    Extent(Extent),
    /// The horizontal and vertical radius. A circle has the same value twice.
    Explicit(L, L),
}

/// A position in the box: the offset of the center of the gradient from the left and top edge.
#[derive(Debug, Clone, PartialEq)]
pub struct Position<L> {
    pub x: L,
    pub y: L,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Radial<L> {
    pub circle: bool,
    pub size: RadialSize<L>,
    pub position: Position<L>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Conic<L> {
    /// The angle of the start of the gradient, in degrees clockwise from pointing up.
    pub from: f32,
    pub position: Position<L>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StopPosition<L> {
    Length(L),
    /// In degrees. Only for conic gradients.
    Angle(f32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stop<L, C> {
    pub color: C,
    /// A stop with two positions is two stops with the same colour.
    pub positions: Vec<StopPosition<L>>,
    /// The components that are missing (`none`) in the colour space that the colours are interpolated in.
    pub missing: [bool; 3],
}

/// The parsed value of `background-image`.
pub type SpecifiedImage = Image<QuantityOrPercentage, Color>;
/// With lengths in pixels. The colour may still be `currentcolor`.
pub type ComputedImage = Image<LengthPercentage, Color>;
/// With colours resolved against `color`.
pub type ResolvedGradient = Gradient<LengthPercentage, PaintColor>;

// ---------------------------------------------------------------------------------------------
// parsing

enum Function {
    Linear,
    Radial,
    Conic,
}

impl<'i> PropertyValue<'i> for SpecifiedImage {
    type Error = StyleParseError;

    fn from_css_property_value(input: &mut Parser<'i>) -> ParseResult<Self> {
        if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
            return Ok(Image::None);
        }
        if let Ok(url) = input.try_parse(|input| input.expect_url()) {
            return Ok(Image::Url(UrlImage::new(&url)));
        }
        let name = input.expect_function()?.clone();
        let (function, repeating) = match_ignore_ascii_case! { &name,
            "linear-gradient" => (Function::Linear, false),
            "repeating-linear-gradient" => (Function::Linear, true),
            "radial-gradient" => (Function::Radial, false),
            "repeating-radial-gradient" => (Function::Radial, true),
            "conic-gradient" => (Function::Conic, false),
            "repeating-conic-gradient" => (Function::Conic, true),
            _ => return Err(ParseError::unexpected_token()),
        };
        input
            .parse_nested_block(|input| parse_gradient(function, repeating, input))
            .map(Image::Gradient)
    }
}

fn parse_gradient<'i>(
    function: Function,
    repeating: bool,
    input: &mut Parser<'i>,
) -> ParseResult<Gradient<QuantityOrPercentage, Color>> {
    // The optional first argument, which configures the shape and the colour space of the
    // interpolation (in either order, each of them optional), is followed by a comma.
    fn leading<'i, T>(
        input: &mut Parser<'i>,
        parse: impl Fn(&mut Parser<'i>) -> ParseResult<T>,
    ) -> (Option<T>, Option<Interpolation>) {
        input
            .try_parse(|input| {
                let mut how = input
                    .try_parse(|input| {
                        parse_interpolation(input)
                            .map_err(|()| input.new_error_for_next_token::<StyleParseError>())
                    })
                    .ok();
                let value = input.try_parse(&parse).ok();
                if how.is_none() {
                    how = input
                        .try_parse(|input| {
                            parse_interpolation(input)
                                .map_err(|()| input.new_error_for_next_token::<StyleParseError>())
                        })
                        .ok();
                }
                if value.is_none() && how.is_none() {
                    return Err(input.new_error_for_next_token::<StyleParseError>());
                }
                input.expect_comma()?;
                Ok::<_, ParseError<StyleParseError>>((value, how))
            })
            .unwrap_or((None, None))
    }

    let (kind, interpolation) = match function {
        Function::Linear => {
            let (value, how) = leading(input, parse_linear_direction);
            (GradientKind::Linear(value.unwrap_or_default()), how)
        }
        Function::Radial => {
            let (value, how) = leading(input, parse_radial);
            let radial = value.unwrap_or_else(|| Radial {
                circle: false,
                size: RadialSize::Extent(Extent::FarthestCorner),
                position: Position::center(),
            });
            (GradientKind::Radial(radial), how)
        }
        Function::Conic => {
            let (value, how) = leading(input, parse_conic);
            let conic = value.unwrap_or_else(|| Conic {
                from: 0.0,
                position: Position::center(),
            });
            (GradientKind::Conic(conic), how)
        }
    };
    let conic = matches!(kind, GradientKind::Conic(_));

    let mut stops = vec![];
    loop {
        stops.push(parse_stop(input, conic)?);
        if input.try_parse(|input| input.expect_comma()).is_err() {
            break;
        }
    }
    if !input.is_exhausted() || stops.is_empty() {
        return Err(input.new_error_for_next_token());
    }
    // Without an `in <space>` the colours are interpolated in Oklab, except those of the legacy sRGB
    // syntaxes, which are in gamma-encoded sRGB (CSS Color 4, 13.3): that is when every stop is one of them.
    let interpolation = interpolation.unwrap_or_else(|| default_interpolation(&stops));
    for stop in &mut stops {
        stop.missing = super::color_mix::missing_components(interpolation.space, &stop.color);
    }
    Ok(Gradient {
        kind,
        repeating,
        interpolation,
        stops,
    })
}

/// Whether a colour has one of the legacy sRGB syntaxes: hex, a name, `rgb()`, `hsl()` or `hwb()` (with
/// alpha too). `currentcolor` has the colour of the element, which is not known here; it counts as one.
fn is_legacy_syntax(color: &Color) -> bool {
    matches!(
        color,
        Color::CurrentColor | Color::Rgba(_) | Color::Hsl(_) | Color::Hwb(_)
    )
}

/// How the colours of a gradient are interpolated when the gradient does not say: in sRGB for legacy
/// sRGB colours only (what the web has always done), else in Oklab (CSS Color 4, 13.3).
fn default_interpolation<L>(stops: &[Stop<L, Color>]) -> Interpolation {
    if stops.iter().all(|stop| is_legacy_syntax(&stop.color)) {
        Interpolation::default()
    } else {
        Interpolation {
            space: super::color_mix::Space::Oklab,
            ..Interpolation::default()
        }
    }
}

fn parse_angle<'i>(input: &mut Parser<'i>) -> ParseResult<f32> {
    if let Ok(degrees) = super::calc::parse_angle(input) {
        return Ok(degrees);
    }
    let token = input.next()?.clone();
    match token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            match_ignore_ascii_case! { unit,
                "deg" => Ok(value),
                "grad" => Ok(value * 0.9),
                "rad" => Ok(value.to_degrees()),
                "turn" => Ok(value * 360.0),
                _ => Err(ParseError::unexpected_token()),
            }
        }
        // a unitless zero is an angle only in the legacy syntax of `linear-gradient()`
        Token::Number { value, .. } if value == 0.0 => Ok(0.0),
        _ => Err(ParseError::unexpected_token()),
    }
}

pub(super) fn parse_side<'i>(input: &mut Parser<'i>) -> ParseResult<Side> {
    let ident = input.expect_ident()?.clone();
    match_ignore_ascii_case! { &ident,
        "left" => Ok(Side::Left),
        "right" => Ok(Side::Right),
        "top" => Ok(Side::Top),
        "bottom" => Ok(Side::Bottom),
        _ => Err(ParseError::unexpected_token()),
    }
}

fn parse_linear_direction<'i>(input: &mut Parser<'i>) -> ParseResult<LinearDirection> {
    if let Ok(angle) = input.try_parse(parse_angle) {
        return Ok(LinearDirection::Angle(angle));
    }
    input.expect_ident_matching("to")?;
    let first = parse_side(input)?;
    let second = input.try_parse(parse_side).ok();
    let horizontal = |s: Side| matches!(s, Side::Left | Side::Right);
    match second {
        None => Ok(LinearDirection::Side(first)),
        Some(second) if horizontal(first) && !horizontal(second) => Ok(LinearDirection::Corner {
            horizontal: first,
            vertical: second,
        }),
        Some(second) if !horizontal(first) && horizontal(second) => Ok(LinearDirection::Corner {
            horizontal: second,
            vertical: first,
        }),
        Some(_) => Err(input.new_error_for_next_token()),
    }
}

pub(super) fn parse_length_percentage<'i>(
    input: &mut Parser<'i>,
) -> ParseResult<QuantityOrPercentage> {
    input
        .try_parse(QuantityOrPercentage::from_css_property_value)
        .map_err(|_| input.new_error_for_next_token())
}

fn parse_radial<'i>(input: &mut Parser<'i>) -> ParseResult<Radial<QuantityOrPercentage>> {
    enum Shape {
        Circle,
        Ellipse,
    }
    enum Size {
        Extent(Extent),
        Explicit(QuantityOrPercentage, Option<QuantityOrPercentage>),
    }
    fn shape<'i>(input: &mut Parser<'i>) -> ParseResult<Shape> {
        let ident = input.expect_ident()?.clone();
        match_ignore_ascii_case! { &ident,
            "circle" => Ok(Shape::Circle),
            "ellipse" => Ok(Shape::Ellipse),
            _ => Err(ParseError::unexpected_token()),
        }
    }
    fn size<'i>(input: &mut Parser<'i>) -> ParseResult<Size> {
        let keyword = input.try_parse(|input| -> ParseResult<Extent> {
            let ident = input.expect_ident()?.clone();
            match_ignore_ascii_case! { &ident,
                "closest-side" => Ok(Extent::ClosestSide),
                "closest-corner" => Ok(Extent::ClosestCorner),
                "farthest-side" => Ok(Extent::FarthestSide),
                "farthest-corner" => Ok(Extent::FarthestCorner),
                _ => Err(ParseError::unexpected_token()),
            }
        });
        if let Ok(extent) = keyword {
            return Ok(Size::Extent(extent));
        }
        let first = parse_length_percentage(input)?;
        let second = input.try_parse(parse_length_percentage).ok();
        Ok(Size::Explicit(first, second))
    }

    let mut parsed_shape = None;
    let mut parsed_size = None;
    loop {
        if parsed_shape.is_none() {
            if let Ok(s) = input.try_parse(shape) {
                parsed_shape = Some(s);
                continue;
            }
        }
        if parsed_size.is_none() {
            if let Ok(s) = input.try_parse(size) {
                parsed_size = Some(s);
                continue;
            }
        }
        break;
    }
    let position = input
        .try_parse(|input| {
            input.expect_ident_matching("at")?;
            parse_position(input)
        })
        .ok();
    if parsed_shape.is_none() && parsed_size.is_none() && position.is_none() {
        return Err(input.new_error_for_next_token());
    }

    // a circle takes one radius that is a length, an ellipse two lengths or percentages
    let is_length = |q: &QuantityOrPercentage| matches!(q, QuantityOrPercentage::Quantity(_));
    let (circle, size) = match (parsed_shape, parsed_size) {
        (Some(Shape::Circle), None) => (true, RadialSize::Extent(Extent::FarthestCorner)),
        (Some(Shape::Ellipse) | None, None) => (false, RadialSize::Extent(Extent::FarthestCorner)),
        (Some(Shape::Circle) | None, Some(Size::Explicit(r, None))) if is_length(&r) => {
            (true, RadialSize::Explicit(r, r))
        }
        (Some(Shape::Ellipse) | None, Some(Size::Explicit(rx, Some(ry)))) => {
            (false, RadialSize::Explicit(rx, ry))
        }
        (Some(Shape::Circle), Some(Size::Extent(extent))) => (true, RadialSize::Extent(extent)),
        (Some(Shape::Ellipse) | None, Some(Size::Extent(extent))) => {
            (false, RadialSize::Extent(extent))
        }
        _ => return Err(input.new_error_for_next_token()),
    };
    Ok(Radial {
        circle,
        size,
        position: position.unwrap_or_else(Position::center),
    })
}

fn parse_conic<'i>(input: &mut Parser<'i>) -> ParseResult<Conic<QuantityOrPercentage>> {
    let from = input
        .try_parse(|input| {
            input.expect_ident_matching("from")?;
            parse_angle(input)
        })
        .ok();
    let position = input
        .try_parse(|input| {
            input.expect_ident_matching("at")?;
            parse_position(input)
        })
        .ok();
    if from.is_none() && position.is_none() {
        return Err(input.new_error_for_next_token());
    }
    Ok(Conic {
        from: from.unwrap_or(0.0),
        position: position.unwrap_or_else(Position::center),
    })
}

impl Position<QuantityOrPercentage> {
    fn center() -> Self {
        Position {
            x: QuantityOrPercentage::Percentage(super::specified::Percentage(0.5)),
            y: QuantityOrPercentage::Percentage(super::specified::Percentage(0.5)),
        }
    }
}

/// `<position>` with one or two values.
fn parse_position<'i>(input: &mut Parser<'i>) -> ParseResult<Position<QuantityOrPercentage>> {
    #[derive(Copy, Clone)]
    enum Item {
        Keyword(Option<Side>),
        Value(QuantityOrPercentage),
    }
    #[derive(PartialEq)]
    enum Axis {
        X,
        Y,
        Either,
    }
    fn item<'i>(input: &mut Parser<'i>) -> ParseResult<Item> {
        if let Ok(value) = input.try_parse(parse_length_percentage) {
            return Ok(Item::Value(value));
        }
        if input
            .try_parse(|input| input.expect_ident_matching("center"))
            .is_ok()
        {
            return Ok(Item::Keyword(None));
        }
        parse_side(input).map(|side| Item::Keyword(Some(side)))
    }
    let axis = |item: &Item| match item {
        Item::Keyword(Some(Side::Left | Side::Right)) => Axis::X,
        Item::Keyword(Some(Side::Top | Side::Bottom)) => Axis::Y,
        _ => Axis::Either,
    };
    let percentage = |p: f32| QuantityOrPercentage::Percentage(super::specified::Percentage(p));
    let value = |item: Item| match item {
        Item::Value(value) => value,
        Item::Keyword(None) => percentage(0.5),
        Item::Keyword(Some(Side::Left | Side::Top)) => percentage(0.0),
        Item::Keyword(Some(Side::Right | Side::Bottom)) => percentage(1.0),
    };

    let first = item(input)?;
    let second = input.try_parse(item).ok();
    let (x, y) = match second {
        None => match axis(&first) {
            Axis::Y => (Item::Keyword(None), first),
            _ => (first, Item::Keyword(None)),
        },
        Some(second) => {
            let both_keywords = matches!((first, second), (Item::Keyword(_), Item::Keyword(_)));
            if axis(&first) != Axis::Y && axis(&second) != Axis::X {
                (first, second)
            } else if both_keywords && axis(&first) != Axis::X && axis(&second) != Axis::Y {
                (second, first)
            } else {
                return Err(input.new_error_for_next_token());
            }
        }
    };
    Ok(Position {
        x: value(x),
        y: value(y),
    })
}

fn parse_stop<'i>(
    input: &mut Parser<'i>,
    conic: bool,
) -> ParseResult<Stop<QuantityOrPercentage, Color>> {
    // A bare position between two colours is a colour hint, which is not supported and fails
    // here because it is not a colour.
    let color = Color::from_css_property_value(input)?;
    let mut positions = vec![];
    while positions.len() < 2 {
        let position =
            input.try_parse(|input| -> ParseResult<StopPosition<QuantityOrPercentage>> {
                if conic {
                    if let Ok(angle) = input.try_parse(parse_angle) {
                        return Ok(StopPosition::Angle(angle));
                    }
                    // a math function may add angles and percentages of the full turn
                    if let Ok(angle) = super::calc::parse_angle_percentage(input, 360.0) {
                        return Ok(StopPosition::Angle(angle));
                    }
                    // a percentage is a fraction of the full turn, a length is not allowed
                    match input.try_parse(Percentage::from_css_property_value) {
                        Ok(value) => Ok(StopPosition::Length(QuantityOrPercentage::Percentage(
                            value,
                        ))),
                        Err(_) => Err(input.new_error_for_next_token()),
                    }
                } else {
                    parse_length_percentage(input).map(StopPosition::Length)
                }
            });
        match position {
            Ok(position) => positions.push(position),
            Err(_) => break,
        }
    }
    Ok(Stop {
        color,
        positions,
        missing: [false; 3],
    })
}

/// The shorthand `background`: `<bg-layer>#? , <final-bg-layer>` where a layer is an image,
/// and the last layer may also have a colour. Positions, sizes, repeat and the other values of
/// a layer are not supported.
#[derive(Debug, Clone)]
pub struct BackgroundShorthand {
    color: Color,
    images: Vec<SpecifiedImage>,
    layers: Vec<LayerStyle>,
}

impl BackgroundShorthand {
    pub fn color(&self) -> Color {
        self.color
    }

    pub fn images(&self) -> CommaSeparated<SpecifiedImage> {
        CommaSeparated::new(self.images.clone())
    }

    pub fn sizes(&self) -> CommaSeparated<SpecifiedSize> {
        CommaSeparated::new(self.layers.iter().map(|layer| layer.size).collect())
    }

    pub fn positions(&self) -> CommaSeparated<SpecifiedPosition> {
        CommaSeparated::new(self.layers.iter().map(|layer| layer.position).collect())
    }

    pub fn repeats(&self) -> CommaSeparated<Repeat> {
        CommaSeparated::new(self.layers.iter().map(|layer| layer.repeat).collect())
    }

    /// The `<box>` of each layer: the origin, `padding-box` if it is not given.
    pub fn origins(&self) -> CommaSeparated<super::specified::BackgroundBox> {
        CommaSeparated::new(
            self.layers
                .iter()
                .map(|layer| {
                    layer
                        .origin
                        .unwrap_or(super::specified::BackgroundBox::PaddingBox)
                })
                .collect(),
        )
    }

    /// The clip of each layer: the second `<box>`, or the first, or `border-box`.
    pub fn clips(&self) -> CommaSeparated<super::specified::BackgroundBox> {
        CommaSeparated::new(
            self.layers
                .iter()
                .map(|layer| {
                    layer
                        .clip
                        .or(layer.origin)
                        .unwrap_or(super::specified::BackgroundBox::BorderBox)
                })
                .collect(),
        )
    }

    /// The shorthand resets `background-blend-mode` to its initial value.
    pub fn blend_modes(&self) -> CommaSeparated<super::specified::BlendMode> {
        CommaSeparated::new(vec![super::specified::BlendMode::Normal])
    }
}

impl<'i> PropertyValue<'i> for BackgroundShorthand {
    type Error = StyleParseError;

    fn from_css_property_value(input: &mut Parser<'i>) -> ParseResult<Self> {
        let mut color = None;
        let mut images = vec![];
        let mut layers = vec![];
        loop {
            // the image, position, repeat and colour of a layer can come in any order
            let mut image = None;
            let mut layer = LayerStyle::default();
            let (mut has_position, mut has_repeat) = (false, false);
            loop {
                if !has_position {
                    if let Ok((position, size)) = input.try_parse(parse_position_and_size) {
                        layer.position = position;
                        layer.size = size.unwrap_or_default();
                        has_position = true;
                        continue;
                    }
                }
                if !has_repeat {
                    if let Ok(repeat) = input.try_parse(Repeat::from_css_property_value) {
                        layer.repeat = repeat;
                        has_repeat = true;
                        continue;
                    }
                }
                if layer.clip.is_none() {
                    if let Ok(parsed) =
                        input.try_parse(super::specified::BackgroundBox::from_css_property_value)
                    {
                        if layer.origin.is_none() {
                            layer.origin = Some(parsed);
                        } else {
                            layer.clip = Some(parsed);
                        }
                        continue;
                    }
                }
                if image.is_none() {
                    if let Ok(parsed) = input.try_parse(SpecifiedImage::from_css_property_value) {
                        image = Some(parsed);
                        continue;
                    }
                }
                if color.is_none() {
                    if let Ok(parsed) = input.try_parse(Color::from_css_property_value) {
                        color = Some(parsed);
                        continue;
                    }
                }
                break;
            }
            if image.is_none()
                && color.is_none()
                && !has_position
                && !has_repeat
                && layer.origin.is_none()
            {
                return Err(input.new_error_for_next_token());
            }
            images.push(image.unwrap_or(Image::None));
            layers.push(layer);
            if input.try_parse(|input| input.expect_comma()).is_err() {
                break;
            }
            // only the final layer has a colour
            if color.is_some() {
                return Err(input.new_error_for_next_token());
            }
        }
        if !input.is_exhausted() {
            return Err(input.new_error_for_next_token());
        }
        Ok(BackgroundShorthand {
            color: color.unwrap_or(Color::Rgba(cssparser_color::RgbaLegacy::new(0, 0, 0, 0.0))),
            images,
            layers,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// computed values

impl ComputedValue<CommaSeparated<SpecifiedImage>> for Vec<ComputedImage> {
    fn from_specified(
        specified: &CommaSeparated<SpecifiedImage>,
        computed: &ComputedValues,
    ) -> Self {
        specified
            .elements()
            .iter()
            .map(|image| match image {
                Image::None => Image::None,
                Image::Gradient(gradient) => Image::Gradient(gradient.compute(computed)),
                Image::Url(url) => Image::Url(url.clone()),
            })
            .collect()
    }
}

impl Gradient<QuantityOrPercentage, Color> {
    fn compute(&self, computed: &ComputedValues) -> Gradient<LengthPercentage, Color> {
        let length = |q: &QuantityOrPercentage| LengthPercentage::from_specified(q, computed);
        let position = |p: &Position<QuantityOrPercentage>| Position {
            x: length(&p.x),
            y: length(&p.y),
        };
        let kind = match &self.kind {
            GradientKind::Linear(direction) => GradientKind::Linear(*direction),
            GradientKind::Radial(radial) => GradientKind::Radial(Radial {
                circle: radial.circle,
                size: match &radial.size {
                    RadialSize::Extent(extent) => RadialSize::Extent(*extent),
                    RadialSize::Explicit(rx, ry) => RadialSize::Explicit(length(rx), length(ry)),
                },
                position: position(&radial.position),
            }),
            GradientKind::Conic(conic) => GradientKind::Conic(Conic {
                from: conic.from,
                position: position(&conic.position),
            }),
        };
        let stops = self
            .stops
            .iter()
            .map(|stop| Stop {
                color: stop.color,
                missing: stop.missing,
                positions: stop
                    .positions
                    .iter()
                    .map(|p| match p {
                        StopPosition::Length(q) => StopPosition::Length(length(q)),
                        StopPosition::Angle(angle) => StopPosition::Angle(*angle),
                    })
                    .collect(),
            })
            .collect();
        Gradient {
            kind,
            repeating: self.repeating,
            interpolation: self.interpolation,
            stops,
        }
    }
}

impl Gradient<LengthPercentage, Color> {
    /// Resolves `currentcolor` to `current`.
    pub fn with_current_color(&self, current: PaintColor) -> ResolvedGradient {
        use super::color::color_to_paint;
        Gradient {
            kind: self.kind.clone(),
            repeating: self.repeating,
            interpolation: self.interpolation,
            stops: self
                .stops
                .iter()
                .map(|stop| Stop {
                    color: match stop.color {
                        Color::CurrentColor => current,
                        color => color_to_paint(color),
                    },
                    positions: stop.positions.clone(),
                    missing: stop.missing,
                })
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// resolving against the box

/// A rectangle used to position or paint a gradient.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct BoxSize {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Gradient geometry in the current drawing coordinates (y pointing down).
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Geometry {
    /// Offset 0 is at `start` and offset 1 at `end`.
    Linear { start: (f32, f32), end: (f32, f32) },
    /// The ellipse with the center and radii at offset 1.
    Radial {
        center: (f32, f32),
        radius: (f32, f32),
    },
    /// A radial gradient between two circles, as used by SVG.
    FocalRadial {
        start: (f32, f32),
        start_radius: f32,
        end: (f32, f32),
        end_radius: f32,
    },
    /// Offset 0 is at `from` degrees clockwise from pointing up and offset 1 is a full turn later.
    /// `radius` reaches the farthest corner of the box.
    Conic {
        center: (f32, f32),
        from: f32,
        radius: f32,
    },
}

/// A colour stop at `offset` along the gradient, in straight extended sRGB.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ResolvedStop {
    pub offset: f32,
    pub color: [f32; 4],
}

/// A gradient for a given box, ready to be painted.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The bounds that the gradient has to cover. This can be larger than the box
    /// used to position a CSS background gradient.
    pub paint: BoxSize,
    pub geometry: Geometry,
    /// Offsets are increasing in `0..=1`; with `Linear` and `Radial` the colours outside are the
    /// ones of the first and last stop. There is at least one stop.
    pub stops: Vec<ResolvedStop>,
    /// Whether the painting has to be clipped to `paint`, which is smaller than the clip that
    /// the gradient is painted with (a tile that is not repeated).
    pub clip: bool,
    /// Set when the gradient is one tile that is repeated: `geometry` and `paint` are then
    /// relative to the top left corner of the tile.
    pub tiling: Option<Tiling>,
}

impl Resolved {
    /// Whether a stop has a colour that sRGB cannot hold (its channels are outside of 0 to 1).
    pub fn has_wide_colors(&self) -> bool {
        self.stops.iter().any(is_wide)
    }
}

/// A gradient that is a tile that repeats, in pixels in the space of the page (y pointing
/// down).
#[derive(Debug, Clone, PartialEq)]
pub struct Tiling {
    /// The top left corner of one tile.
    pub origin: (f32, f32),
    pub size: (f32, f32),
    /// The distance between the tiles, which is the size unless they are spaced out.
    pub step: (f32, f32),
    /// The box that is covered with tiles.
    pub region: BoxSize,
}

/// More repeats than this are painted as the average colour.
const MAX_REPEATS: f32 = 1000.0;
/// The number of steps a transition between different opacities is split into, to interpolate
/// like premultiplied colours.
const ALPHA_STEPS: usize = 8;

impl ResolvedGradient {
    /// The gradient for the box `area` (the padding box), to paint into `paint` (the border
    /// box). `None` if the box has no area.
    pub fn resolve(&self, area: BoxSize, paint: BoxSize) -> Option<Resolved> {
        if area.width <= 0.0 || area.height <= 0.0 {
            return None;
        }
        let px =
            |lp: &LengthPercentage, container: f32| lp.absolute(PixelLength(container)).to_px();
        let position = |p: &Position<LengthPercentage>| {
            (
                area.x + px(&p.x, area.width),
                area.y + px(&p.y, area.height),
            )
        };

        // the geometry, and the length that stop positions in lengths are relative to
        let (geometry, length) = match &self.kind {
            GradientKind::Linear(direction) => {
                let (w, h) = (area.width, area.height);
                let (dx, dy) = match *direction {
                    LinearDirection::Angle(degrees) => {
                        let radians = degrees.to_radians();
                        (radians.sin(), -radians.cos())
                    }
                    LinearDirection::Side(Side::Top) => (0.0, -1.0),
                    LinearDirection::Side(Side::Bottom) => (0.0, 1.0),
                    LinearDirection::Side(Side::Left) => (-1.0, 0.0),
                    LinearDirection::Side(Side::Right) => (1.0, 0.0),
                    LinearDirection::Corner {
                        horizontal,
                        vertical,
                    } => {
                        let sx = if horizontal == Side::Right { 1.0 } else { -1.0 };
                        let sy = if vertical == Side::Bottom { 1.0 } else { -1.0 };
                        let (vx, vy) = (sx * h, sy * w);
                        let norm = vx.hypot(vy);
                        (vx / norm, vy / norm)
                    }
                };
                let length = (w * dx).abs() + (h * dy).abs();
                let (cx, cy) = (area.x + w / 2.0, area.y + h / 2.0);
                let half = length / 2.0;
                (
                    Geometry::Linear {
                        start: (cx - dx * half, cy - dy * half),
                        end: (cx + dx * half, cy + dy * half),
                    },
                    length,
                )
            }
            GradientKind::Radial(radial) => {
                let (cx, cy) = position(&radial.position);
                let (left, right) = (cx - area.x, area.x + area.width - cx);
                let (top, bottom) = (cy - area.y, area.y + area.height - cy);
                let (left, right, top, bottom) = (left.abs(), right.abs(), top.abs(), bottom.abs());
                let (rx, ry) = match &radial.size {
                    RadialSize::Explicit(rx, ry) => (px(rx, area.width), px(ry, area.height)),
                    RadialSize::Extent(extent) => {
                        let (nearest_x, nearest_y) = (left.min(right), top.min(bottom));
                        let (far_x, far_y) = (left.max(right), top.max(bottom));
                        match (extent, radial.circle) {
                            (Extent::ClosestSide, true) => {
                                let r = nearest_x.min(nearest_y);
                                (r, r)
                            }
                            (Extent::FarthestSide, true) => {
                                let r = far_x.max(far_y);
                                (r, r)
                            }
                            (Extent::ClosestCorner, true) => {
                                let r = nearest_x.hypot(nearest_y);
                                (r, r)
                            }
                            (Extent::FarthestCorner, true) => {
                                let r = far_x.hypot(far_y);
                                (r, r)
                            }
                            (Extent::ClosestSide, false) => (nearest_x, nearest_y),
                            (Extent::FarthestSide, false) => (far_x, far_y),
                            // the ellipse through the corner with the aspect ratio that the
                            // ellipse of the corresponding side keyword would have
                            (Extent::ClosestCorner, false) => {
                                let scale = std::f32::consts::SQRT_2;
                                (nearest_x * scale, nearest_y * scale)
                            }
                            (Extent::FarthestCorner, false) => {
                                let scale = std::f32::consts::SQRT_2;
                                (far_x * scale, far_y * scale)
                            }
                        }
                    }
                };
                // radii of zero would divide by zero; the ellipse is then painted as if it
                // were extremely small, so the whole box gets the colour of the last stop
                let (rx, ry) = (rx.max(1e-3), ry.max(1e-3));
                (
                    Geometry::Radial {
                        center: (cx, cy),
                        radius: (rx, ry),
                    },
                    rx,
                )
            }
            GradientKind::Conic(conic) => {
                let center = position(&conic.position);
                let farthest_x = (center.0 - paint.x)
                    .abs()
                    .max((paint.x + paint.width - center.0).abs());
                let farthest_y = (center.1 - paint.y)
                    .abs()
                    .max((paint.y + paint.height - center.1).abs());
                let radius = farthest_x.hypot(farthest_y);
                (
                    Geometry::Conic {
                        center,
                        from: conic.from,
                        radius,
                    },
                    360.0,
                )
            }
        };

        let stops = resolve_stop_offsets(
            &self.stops,
            length,
            matches!(self.kind, GradientKind::Conic(_)),
            self.interpolation,
        );
        let stops = if self.repeating {
            repeat_stops(stops)
        } else {
            stops
        };
        let stops = clip_stops(stops);
        Some(Resolved {
            paint,
            geometry,
            stops: with_steps(&stops, self.interpolation),
            clip: false,
            tiling: None,
        })
    }
}

/// Assigns an offset to every stop and returns them in order. Offsets are fractions of the
/// gradient line (or of the full turn for a conic gradient).
/// https://www.w3.org/TR/css-images-3/#color-stop-fixup
fn resolve_stop_offsets(
    stops: &[Stop<LengthPercentage, PaintColor>],
    length: f32,
    conic: bool,
    how: Interpolation,
) -> Vec<(f32, PaintColor)> {
    let to_offset = |position: &StopPosition<LengthPercentage>| match position {
        StopPosition::Angle(degrees) => degrees / 360.0,
        StopPosition::Length(lp) if conic => lp.absolute(PixelLength(1.0)).to_px(),
        StopPosition::Length(lp) => lp.absolute(PixelLength(length)).to_px() / length,
    };

    // a stop with two positions is two stops
    let mut list: Vec<(Option<f32>, PaintColor, [bool; 3])> = vec![];
    for stop in stops {
        match stop.positions.as_slice() {
            [] => list.push((None, stop.color, stop.missing)),
            positions => {
                for position in positions {
                    list.push((Some(to_offset(position)), stop.color, stop.missing));
                }
            }
        }
    }

    if let Some(first) = list.first_mut() {
        first.0.get_or_insert(0.0);
    }
    if let Some(last) = list.last_mut() {
        last.0.get_or_insert(1.0);
    }
    // an offset smaller than an earlier one is raised to it
    let mut highest = f32::NEG_INFINITY;
    for (offset, _, _) in list.iter_mut() {
        if let Some(offset) = offset {
            if *offset < highest {
                *offset = highest;
            }
            highest = *offset;
        }
    }
    // runs of stops without a position are spread evenly between the stops around them
    let mut index = 0;
    while index < list.len() {
        if list[index].0.is_some() {
            index += 1;
            continue;
        }
        let run_start = index;
        while list[index].0.is_none() {
            index += 1;
        }
        let before = list[run_start - 1].0.unwrap();
        let after = list[index].0.unwrap();
        let count = (index - run_start + 1) as f32;
        for (n, entry) in list[run_start..index].iter_mut().enumerate() {
            entry.0 = Some(before + (after - before) * (n + 1) as f32 / count);
        }
    }
    if !list.iter().any(|entry| entry.2.iter().any(|&m| m)) {
        return list
            .into_iter()
            .map(|(offset, color, _)| (offset.unwrap(), color))
            .collect();
    }
    // the missing components take the values of the neighbours
    let colors: Vec<([f32; 4], [bool; 3])> = list
        .iter()
        .map(|entry| (entry.1.to_extended_srgb(), entry.2))
        .collect();
    super::color_mix::fill_missing(how, &colors)
        .into_iter()
        .map(|(index, color)| {
            (
                list[index].0.unwrap(),
                PaintColor::from_extended_srgb([color[0], color[1], color[2]], color[3]),
            )
        })
        .collect()
}

/// Repeats the stops over the range `0..=1`.
fn repeat_stops(stops: Vec<(f32, PaintColor)>) -> Vec<(f32, PaintColor)> {
    let first = stops.first().map_or(0.0, |s| s.0);
    let last = stops.last().map_or(0.0, |s| s.0);
    let period = last - first;
    let first_copy = ((0.0 - last) / period).floor();
    let last_copy = ((1.0 - first) / period).ceil();
    if !(period > 0.0) || !(last_copy - first_copy < MAX_REPEATS) {
        // all stops at the same position, or too many to be told apart: the average colour
        let n = stops.len().max(1) as f32;
        // (the mean of the colours, in sRGB, with the channels that a colour outside of it has)
        let mean = |channel: usize| {
            stops
                .iter()
                .map(|s| s.1.to_extended_srgb()[channel])
                .sum::<f32>()
                / n
        };
        let color = PaintColor::from_extended_srgb([mean(0), mean(1), mean(2)], mean(3));
        return vec![(0.0, color)];
    }
    let mut repeated = Vec::with_capacity(stops.len() * (last_copy - first_copy + 1.0) as usize);
    let mut copy = first_copy;
    while copy <= last_copy {
        repeated.extend(
            stops
                .iter()
                .map(|&(offset, color)| (offset + copy * period, color)),
        );
        copy += 1.0;
    }
    repeated
}

fn rgba_components(color: PaintColor) -> [f32; 4] {
    // (the colours of a gradient are interpolated in sRGB, from the channels that a colour outside of it
    // has: they are outside of 0 to 1 and nothing is clipped here)
    color.to_extended_srgb()
}

/// Whether a stop has a colour that sRGB cannot hold.
fn is_wide(stop: &ResolvedStop) -> bool {
    stop.color[..3]
        .iter()
        .any(|channel| !(-0.001..=1.001).contains(channel))
}

/// Interpolates premultiplied colours.
fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let alpha = a[3] + (b[3] - a[3]) * t;
    if alpha <= 0.0 {
        // fully transparent: the color does not matter, keep the one of the nearer stop
        return if t < 0.5 {
            [a[0], a[1], a[2], 0.0]
        } else {
            [b[0], b[1], b[2], 0.0]
        };
    }
    let mut result = [0.0, 0.0, 0.0, alpha];
    for i in 0..3 {
        let premultiplied = a[i] * a[3] * (1.0 - t) + b[i] * b[3] * t;
        result[i] = premultiplied / alpha;
    }
    result
}

/// Cuts the stops to the range `0..=1`, with stops at the ends if they are in the middle of a
/// transition.
fn clip_stops(stops: Vec<(f32, PaintColor)>) -> Vec<ResolvedStop> {
    let stops: Vec<(f32, [f32; 4])> = stops
        .into_iter()
        .map(|(o, c)| (o, rgba_components(c)))
        .collect();
    let color_at = |at: f32| -> [f32; 4] {
        // the colour of a hard transition at `at` is the one after it
        let mut previous = stops[0];
        if at < previous.0 {
            return previous.1;
        }
        for &next in &stops[1..] {
            if at < next.0 {
                let t = (at - previous.0) / (next.0 - previous.0);
                return mix(previous.1, next.1, t);
            }
            previous = next;
        }
        previous.1
    };

    let mut result = vec![];
    let first = stops[0].0;
    let last = stops[stops.len() - 1].0;
    if first >= 0.0 || stops.len() == 1 {
        // the first stop is inside; the rest follows
    } else {
        result.push(ResolvedStop {
            offset: 0.0,
            color: color_at(0.0),
        });
    }
    for &(offset, color) in &stops {
        if offset >= 0.0 && offset <= 1.0 {
            result.push(ResolvedStop { offset, color });
        }
    }
    if last > 1.0 {
        // the colour just before 1.0 for a stop pair that straddles it
        let color = {
            let mut previous = stops[0];
            let mut color = stops[0].1;
            for &next in &stops[1..] {
                if next.0 > 1.0 && previous.0 <= 1.0 && next.0 > previous.0 {
                    color = mix(
                        previous.1,
                        next.1,
                        (1.0 - previous.0) / (next.0 - previous.0),
                    );
                    break;
                }
                previous = next;
            }
            color
        };
        result.push(ResolvedStop { offset: 1.0, color });
    }
    if result.is_empty() {
        // all stops are outside of the range, on the same side
        let color = if last < 0.0 {
            stops[stops.len() - 1].1
        } else {
            stops[0].1
        };
        result.push(ResolvedStop { offset: 0.0, color });
    }
    result
}

/// The most stops that the transitions of a gradient are cut into, for the colour spaces that
/// are not sRGB.
const SPACE_STOPS: usize = 4096;

/// Adds stops so that linear interpolation between the stops of straight sRGB colours gives (nearly)
/// the colours that the gradient has in its colour space: in sRGB only the transitions between
/// opacities need them (premultiplied interpolation), in another space every transition does.
fn with_steps(stops: &[ResolvedStop], how: Interpolation) -> Vec<ResolvedStop> {
    // (the transitions of a gradient with a colour outside of sRGB are cut into steps too: the shading
    // of the PDF interpolates in the space of its profile and not in sRGB)
    if how.space == super::color_mix::Space::Srgb && !stops.iter().any(is_wide) {
        return with_premultiplied_steps(stops);
    }
    let transitions = stops
        .windows(2)
        .filter(|pair| pair[1].offset > pair[0].offset && pair[0].color != pair[1].color)
        .count()
        .max(1);
    // (more steps for the spaces where the path of the colours is further from a straight line)
    let steps = (SPACE_STOPS / transitions).clamp(1, 24);
    let mut result = Vec::with_capacity(stops.len() + transitions * steps);
    for (index, &stop) in stops.iter().enumerate() {
        result.push(stop);
        if let Some(&next) = stops.get(index + 1) {
            if next.offset > stop.offset && stop.color != next.color {
                for step in 1..steps {
                    let t = step as f32 / steps as f32;
                    result.push(ResolvedStop {
                        offset: stop.offset + (next.offset - stop.offset) * t,
                        color: super::color_mix::interpolate(how, stop.color, next.color, t),
                    });
                }
            }
        }
    }
    result
}

/// Adds stops in transitions between different opacities, so that linear interpolation between
/// the stops of straight colours gives (nearly) the colours of premultiplied interpolation.
fn with_premultiplied_steps(stops: &[ResolvedStop]) -> Vec<ResolvedStop> {
    let mut result = Vec::with_capacity(stops.len());
    for (index, &stop) in stops.iter().enumerate() {
        result.push(stop);
        if let Some(&next) = stops.get(index + 1) {
            if (stop.color[3] - next.color[3]).abs() > f32::EPSILON && next.offset > stop.offset {
                for step in 1..ALPHA_STEPS {
                    let t = step as f32 / ALPHA_STEPS as f32;
                    result.push(ResolvedStop {
                        offset: stop.offset + (next.offset - stop.offset) * t,
                        color: mix(stop.color, next.color, t),
                    });
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(css: &str) -> Option<SpecifiedImage> {
        let mut parser = Parser::new(css);
        let image = SpecifiedImage::from_css_property_value(&mut parser).ok()?;
        parser.is_exhausted().then_some(image)
    }

    fn gradient(css: &str) -> Gradient<QuantityOrPercentage, Color> {
        match parse(css) {
            Some(Image::Gradient(gradient)) => gradient,
            other => panic!("{css:?} parsed as {other:?}"),
        }
    }

    #[test]
    fn the_default_space_is_srgb_for_legacy_colours_and_oklab_for_the_others() {
        let space = |css| gradient(css).interpolation.space;
        use super::super::color_mix::Space;
        // hex, names, rgb(), hsl() and hwb(), also with alpha, and currentcolor
        assert_eq!(space("linear-gradient(red, #00f)"), Space::Srgb);
        assert_eq!(
            space(
                "linear-gradient(rgb(255 0 0 / 50%), hsl(120 100% 50%), hwb(0 0% 0%), transparent)"
            ),
            Space::Srgb
        );
        assert_eq!(space("linear-gradient(currentcolor, white)"), Space::Srgb);
        // any other syntax, also one that is sRGB, makes it Oklab, and so does a mix with a legacy one
        assert_eq!(
            space("linear-gradient(color(srgb 1 0 0), blue)"),
            Space::Oklab
        );
        assert_eq!(
            space("linear-gradient(red, color(display-p3 0 1 0))"),
            Space::Oklab
        );
        assert_eq!(
            space("radial-gradient(lab(50 40 30), oklch(0.6 0.2 120))"),
            Space::Oklab
        );
        assert_eq!(space("conic-gradient(red, lch(50 50 50))"), Space::Oklab);
        // what the gradient says wins
        assert_eq!(
            space("linear-gradient(in srgb, color(display-p3 1 0 0), color(display-p3 0 1 0))"),
            Space::Srgb
        );
        assert_eq!(space("linear-gradient(in lab, red, blue)"), Space::Lab);
    }

    #[test]
    fn the_color_space_of_the_interpolation_comes_before_or_after_the_shape() {
        use super::super::color_mix::{HueMethod, Space};
        let space = |css| gradient(css).interpolation;
        assert_eq!(
            space("linear-gradient(red, blue)"),
            Interpolation::default()
        );
        let oklab = Interpolation {
            space: Space::Oklab,
            method: HueMethod::Shorter,
        };
        assert_eq!(space("linear-gradient(in oklab, red, blue)"), oklab);
        assert_eq!(
            space("linear-gradient(in oklab to right, red, blue)"),
            oklab
        );
        assert_eq!(
            space("linear-gradient(to right in oklab, red, blue)"),
            oklab
        );
        assert_eq!(
            space("radial-gradient(circle at 10% 20% in oklab, red, blue)"),
            oklab
        );
        assert_eq!(
            space("conic-gradient(from 90deg in oklab, red, blue)"),
            oklab
        );
        assert_eq!(
            space("linear-gradient(in hsl longer hue, red, blue)"),
            Interpolation {
                space: Space::Hsl,
                method: HueMethod::Longer
            }
        );
        assert_eq!(
            gradient("linear-gradient(in oklab to right, red, blue)").kind,
            GradientKind::Linear(LinearDirection::Side(Side::Right))
        );
        // a hue method is for the polar spaces only, and the space has to be one that is known
        assert!(parse("linear-gradient(in oklab longer hue, red, blue)").is_none());
        assert!(parse("linear-gradient(in bogus, red, blue)").is_none());
    }

    #[test]
    fn a_space_that_is_not_srgb_adds_stops_that_follow_it() {
        use super::super::color_mix::Space;
        let stops = |space| {
            let how = Interpolation {
                space,
                method: Default::default(),
            };
            let red = ResolvedStop {
                offset: 0.0,
                color: [1.0, 0.0, 0.0, 1.0],
            };
            let blue = ResolvedStop {
                offset: 1.0,
                color: [0.0, 0.0, 1.0, 1.0],
            };
            with_steps(&[red, blue], how)
        };
        assert_eq!(stops(Space::Srgb).len(), 2);
        let oklab = stops(Space::Oklab);
        assert!(oklab.len() > 8);
        // the offsets increase, and the middle is not the mean in sRGB
        assert!(oklab.windows(2).all(|pair| pair[0].offset < pair[1].offset));
        let middle = oklab
            .iter()
            .min_by(|a, b| (a.offset - 0.5).abs().total_cmp(&(b.offset - 0.5).abs()))
            .unwrap();
        assert!(
            (middle.color[0] - 0.5).abs() > 0.05 || (middle.color[2] - 0.5).abs() > 0.05,
            "{middle:?}"
        );
        // the ends are the colours of the stops
        assert_eq!(oklab.first().unwrap().color, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(oklab.last().unwrap().color, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn linear_defaults_to_bottom() {
        let g = gradient("linear-gradient(red, blue)");
        assert_eq!(
            g.kind,
            GradientKind::Linear(LinearDirection::Side(Side::Bottom))
        );
        assert_eq!(g.stops.len(), 2);
        assert!(!g.repeating);
    }

    #[test]
    fn linear_directions() {
        let direction = |css| match gradient(css).kind {
            GradientKind::Linear(d) => d,
            _ => panic!(),
        };
        assert_eq!(
            direction("linear-gradient(45deg, red, blue)"),
            LinearDirection::Angle(45.0)
        );
        assert_eq!(
            direction("linear-gradient(0.25turn, red, blue)"),
            LinearDirection::Angle(90.0)
        );
        assert_eq!(
            direction("linear-gradient(to right, red, blue)"),
            LinearDirection::Side(Side::Right)
        );
        let corner = LinearDirection::Corner {
            horizontal: Side::Left,
            vertical: Side::Top,
        };
        assert_eq!(direction("linear-gradient(to left top, red, blue)"), corner);
        assert_eq!(direction("linear-gradient(to top left, red, blue)"), corner);
        assert!(parse("linear-gradient(to left right, red, blue)").is_none());
    }

    #[test]
    fn stops_have_up_to_two_positions() {
        let g = gradient("linear-gradient(red 10%, yellow 20% 30%, blue)");
        let counts: Vec<_> = g.stops.iter().map(|s| s.positions.len()).collect();
        assert_eq!(counts, [1, 2, 0]);
        assert!(parse("linear-gradient(red 1px 2px 3px, blue)").is_none());
    }

    #[test]
    fn invalid_gradients_are_rejected() {
        assert!(parse("linear-gradient()").is_none());
        assert!(
            parse("linear-gradient(red, 50%, blue)").is_none(),
            "colour hints are unsupported"
        );
        assert!(parse("linear-gradient(red 10deg, blue)").is_none());
        assert!(parse("foo-gradient(red, blue)").is_none());
        assert!(parse("conic-gradient(red 10px, blue)").is_none());
    }

    #[test]
    fn a_single_colour_stop_is_a_gradient() {
        // (CSS Images 4: the colour list has one stop at least)
        assert_eq!(
            gradient("linear-gradient(to right in oklch, red 50%)")
                .stops
                .len(),
            1
        );
        assert_eq!(gradient("radial-gradient(blue)").stops.len(), 1);
    }

    #[test]
    fn none_is_an_image() {
        assert_eq!(parse("none"), Some(Image::None));
    }

    #[test]
    fn radial_shapes_and_sizes() {
        let radial = |css| match gradient(css).kind {
            GradientKind::Radial(r) => r,
            _ => panic!(),
        };
        let r = radial("radial-gradient(red, blue)");
        assert!(!r.circle);
        assert_eq!(r.size, RadialSize::Extent(Extent::FarthestCorner));
        let r = radial("radial-gradient(circle closest-side at 10px 20%, red, blue)");
        assert!(r.circle);
        assert_eq!(r.size, RadialSize::Extent(Extent::ClosestSide));
        let r = radial("radial-gradient(40px at top left, red, blue)");
        assert!(r.circle, "a single length is a circle");
        assert!(matches!(r.size, RadialSize::Explicit(..)));
        let r = radial("radial-gradient(40px 20px, red, blue)");
        assert!(!r.circle);
        // percentages are not valid radii for circles
        assert!(parse("radial-gradient(circle 50%, red, blue)").is_none());
        assert!(parse("radial-gradient(circle 10px 20px, red, blue)").is_none());
        assert!(parse("radial-gradient(ellipse 10px, red, blue)").is_none());
    }

    #[test]
    fn positions() {
        let position = |css| match gradient(css).kind {
            GradientKind::Radial(r) => (r.position.x, r.position.y),
            _ => panic!(),
        };
        let pct = |p: f32| QuantityOrPercentage::Percentage(super::super::specified::Percentage(p));
        assert_eq!(
            position("radial-gradient(at left, red, blue)"),
            (pct(0.0), pct(0.5))
        );
        assert_eq!(
            position("radial-gradient(at top, red, blue)"),
            (pct(0.5), pct(0.0))
        );
        assert_eq!(
            position("radial-gradient(at bottom right, red, blue)"),
            (pct(1.0), pct(1.0))
        );
        assert_eq!(
            position("radial-gradient(at right bottom, red, blue)"),
            (pct(1.0), pct(1.0))
        );
        assert_eq!(
            position("radial-gradient(at center top, red, blue)"),
            (pct(0.5), pct(0.0))
        );
        assert!(parse("radial-gradient(at left right, red, blue)").is_none());
        assert!(parse("radial-gradient(at top bottom, red, blue)").is_none());
    }

    #[test]
    fn conic() {
        let g = gradient("conic-gradient(from 90deg at 25% 75%, red 0deg, blue 50%, red)");
        match g.kind {
            GradientKind::Conic(c) => assert_eq!(c.from, 90.0),
            _ => panic!(),
        }
        assert!(matches!(g.stops[0].positions[0], StopPosition::Angle(_)));
        assert!(parse("repeating-conic-gradient(red, blue 30deg)").is_some());
    }

    // computed gradients for the tests of resolving

    fn px(value: f32) -> LengthPercentage {
        LengthPercentage::PixelLength(PixelLength(value))
    }

    fn pct(value: f32) -> LengthPercentage {
        LengthPercentage::Percentage(super::super::specified::Percentage(value))
    }

    const RED: PaintColor = PaintColor::srgb(255, 0, 0, 255);
    const BLUE: PaintColor = PaintColor::srgb(0, 0, 255, 255);
    const BOX: BoxSize = BoxSize {
        x: 10.0,
        y: 20.0,
        width: 200.0,
        height: 100.0,
    };

    fn stop(
        color: PaintColor,
        positions: &[LengthPercentage],
    ) -> Stop<LengthPercentage, PaintColor> {
        Stop {
            color,
            positions: positions
                .iter()
                .cloned()
                .map(StopPosition::Length)
                .collect(),
            missing: [false; 3],
        }
    }

    fn linear(
        direction: LinearDirection,
        stops: Vec<Stop<LengthPercentage, PaintColor>>,
    ) -> ResolvedGradient {
        Gradient {
            kind: GradientKind::Linear(direction),
            repeating: false,
            interpolation: Default::default(),
            stops,
        }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn to_bottom_goes_through_the_box_vertically() {
        let g = linear(
            LinearDirection::default(),
            vec![stop(RED, &[]), stop(BLUE, &[])],
        );
        let resolved = g.resolve(BOX, BOX).unwrap();
        match resolved.geometry {
            Geometry::Linear { start, end } => {
                assert!(close(start.0, 110.0) && close(start.1, 20.0));
                assert!(close(end.0, 110.0) && close(end.1, 120.0));
            }
            _ => panic!(),
        }
        assert_eq!(resolved.stops.len(), 2);
        assert_eq!(resolved.stops[0].offset, 0.0);
        assert_eq!(resolved.stops[1].offset, 1.0);
        assert_eq!(resolved.stops[1].color, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn angles_use_the_length_of_the_gradient_line() {
        // 90deg: left to right across the full width
        let g = linear(
            LinearDirection::Angle(90.0),
            vec![stop(RED, &[]), stop(BLUE, &[])],
        );
        match g.resolve(BOX, BOX).unwrap().geometry {
            Geometry::Linear { start, end } => {
                assert!(close(start.0, 10.0) && close(end.0, 210.0));
                assert!(close(start.1, 70.0) && close(end.1, 70.0));
            }
            _ => panic!(),
        }
        // 45deg: the line is |w sin| + |h cos| long, so that the corners get the end colours
        let g = linear(
            LinearDirection::Angle(45.0),
            vec![stop(RED, &[]), stop(BLUE, &[])],
        );
        match g.resolve(BOX, BOX).unwrap().geometry {
            Geometry::Linear { start, end } => {
                let length = ((end.0 - start.0).powi(2) + (end.1 - start.1).powi(2)).sqrt();
                assert!(close(
                    length,
                    (200.0 + 100.0) * std::f32::consts::FRAC_1_SQRT_2
                ));
            }
            _ => panic!(),
        }
    }

    #[test]
    fn corner_directions_put_the_50_percent_line_through_the_other_corners() {
        let g = linear(
            LinearDirection::Corner {
                horizontal: Side::Right,
                vertical: Side::Top,
            },
            vec![stop(RED, &[]), stop(BLUE, &[])],
        );
        let Geometry::Linear { start, end } = g.resolve(BOX, BOX).unwrap().geometry else {
            panic!()
        };
        // the top left and bottom right corners are on the line of offset 1/2, which is
        // perpendicular to the gradient line through the center
        let (dx, dy) = (end.0 - start.0, end.1 - start.1);
        let center = (110.0, 70.0);
        for corner in [(10.0, 20.0), (210.0, 120.0)] {
            let projection = (corner.0 - center.0) * dx + (corner.1 - center.1) * dy;
            assert!(projection.abs() < 1e-2, "{projection}");
        }
        // and the top right corner is at the end
        let projection = ((210.0 - center.0) * dx + (20.0 - center.1) * dy) / (dx * dx + dy * dy);
        assert!(close(projection, 0.5));
    }

    #[test]
    fn stop_positions_are_fixed_up() {
        // the middle stop has no position and is placed halfway; the offset that goes backwards
        // is raised
        let g = linear(
            LinearDirection::default(),
            vec![
                stop(RED, &[pct(0.2)]),
                stop(RED, &[]),
                stop(BLUE, &[pct(0.6)]),
                stop(BLUE, &[pct(0.4)]),
            ],
        );
        let offsets: Vec<f32> = g
            .resolve(BOX, BOX)
            .unwrap()
            .stops
            .iter()
            .map(|s| s.offset)
            .collect();
        assert_eq!(offsets.len(), 4);
        assert!(close(offsets[0], 0.2) && close(offsets[1], 0.4));
        assert!(close(offsets[2], 0.6) && close(offsets[3], 0.6));
    }

    #[test]
    fn lengths_are_relative_to_the_gradient_line() {
        let g = linear(
            LinearDirection::default(),
            vec![stop(RED, &[px(25.0)]), stop(BLUE, &[px(75.0)])],
        );
        let offsets: Vec<f32> = g
            .resolve(BOX, BOX)
            .unwrap()
            .stops
            .iter()
            .map(|s| s.offset)
            .collect();
        assert!(close(offsets[0], 0.25) && close(offsets[1], 0.75));
    }

    #[test]
    fn two_positions_make_a_hard_stop() {
        let g = linear(
            LinearDirection::default(),
            vec![
                stop(RED, &[pct(0.0), pct(0.5)]),
                stop(BLUE, &[pct(0.5), pct(1.0)]),
            ],
        );
        let stops = g.resolve(BOX, BOX).unwrap().stops;
        assert_eq!(stops.len(), 4);
        assert_eq!(stops[1].offset, stops[2].offset);
    }

    #[test]
    fn stops_outside_the_range_are_cut_with_the_colour_at_the_edge() {
        let g = linear(
            LinearDirection::default(),
            vec![stop(RED, &[pct(-1.0)]), stop(BLUE, &[pct(1.0)])],
        );
        let stops = g.resolve(BOX, BOX).unwrap().stops;
        assert_eq!(stops.len(), 2);
        assert_eq!(stops[0].offset, 0.0);
        // halfway between red and blue
        assert!(close(stops[0].color[0], 0.5) && close(stops[0].color[2], 0.5));
        assert_eq!(stops[1].offset, 1.0);
    }

    #[test]
    fn repeating_gradients_fill_the_range() {
        let mut g = linear(
            LinearDirection::default(),
            vec![stop(RED, &[pct(0.0)]), stop(BLUE, &[pct(0.25)])],
        );
        g.repeating = true;
        let stops = g.resolve(BOX, BOX).unwrap().stops;
        // four periods; every period goes red to blue, with a hard step back
        assert!(stops.len() >= 8, "{stops:?}");
        assert_eq!(stops[0].color, [1.0, 0.0, 0.0, 1.0]);
        let steps: Vec<_> = stops
            .windows(2)
            .filter(|w| close(w[0].offset, w[1].offset) && w[0].offset > 0.0 && w[0].offset < 1.0)
            .collect();
        assert_eq!(steps.len(), 3);
        for window in steps {
            assert_eq!(window[0].color, [0.0, 0.0, 1.0, 1.0]);
            assert_eq!(window[1].color, [1.0, 0.0, 0.0, 1.0]);
        }
    }

    #[test]
    fn repeating_gradient_without_period_is_the_average() {
        let mut g = linear(
            LinearDirection::default(),
            vec![stop(RED, &[pct(0.5)]), stop(BLUE, &[pct(0.5)])],
        );
        g.repeating = true;
        let stops = g.resolve(BOX, BOX).unwrap().stops;
        assert_eq!(stops.len(), 1);
        assert!((stops[0].color[0] - 0.5).abs() < 0.01);
    }

    #[test]
    fn transparent_stops_keep_the_other_colour() {
        // premultiplied interpolation: red fades out without going through black
        let transparent = PaintColor::srgb(0, 0, 0, 0);
        let g = linear(
            LinearDirection::default(),
            vec![stop(RED, &[]), stop(transparent, &[])],
        );
        let stops = g.resolve(BOX, BOX).unwrap().stops;
        assert!(stops.len() > 2);
        for stop in &stops[..stops.len() - 1] {
            assert!(
                close(stop.color[0], 1.0) && close(stop.color[1], 0.0),
                "{stop:?}"
            );
        }
        assert!(close(stops[stops.len() / 2].color[3], 0.5) || stops.len() % 2 == 0);
        assert_eq!(stops.last().unwrap().color[3], 0.0);
    }

    fn radial(radial: Radial<LengthPercentage>) -> ResolvedGradient {
        Gradient {
            kind: GradientKind::Radial(radial),
            repeating: false,
            interpolation: Default::default(),
            stops: vec![stop(RED, &[]), stop(BLUE, &[])],
        }
    }

    fn center() -> Position<LengthPercentage> {
        Position {
            x: pct(0.5),
            y: pct(0.5),
        }
    }

    #[test]
    fn radial_extents() {
        let radius = |circle, extent| {
            let g = radial(Radial {
                circle,
                size: RadialSize::Extent(extent),
                position: center(),
            });
            match g.resolve(BOX, BOX).unwrap().geometry {
                Geometry::Radial { center, radius } => {
                    assert!(close(center.0, 110.0) && close(center.1, 70.0));
                    radius
                }
                _ => panic!(),
            }
        };
        assert_eq!(radius(true, Extent::ClosestSide), (50.0, 50.0));
        assert_eq!(radius(true, Extent::FarthestSide), (100.0, 100.0));
        let (rx, ry) = radius(false, Extent::FarthestCorner);
        // the ellipse that goes through the corner and has the aspect ratio of the box
        assert!(
            close(rx, 100.0 * std::f32::consts::SQRT_2)
                && close(ry, 50.0 * std::f32::consts::SQRT_2)
        );
        let (rx, _) = radius(true, Extent::FarthestCorner);
        assert!(close(rx, 100.0f32.hypot(50.0)));
    }

    #[test]
    fn radial_with_a_corner_center() {
        let g = radial(Radial {
            circle: true,
            size: RadialSize::Extent(Extent::ClosestCorner),
            position: Position {
                x: pct(0.0),
                y: pct(0.0),
            },
        });
        let Geometry::Radial { center, radius } = g.resolve(BOX, BOX).unwrap().geometry else {
            panic!()
        };
        assert_eq!(center, (10.0, 20.0));
        assert!(radius.0 < 1e-2, "the closest corner is the center itself");
    }

    #[test]
    fn explicit_radii_resolve_percentages_against_the_box() {
        let g = radial(Radial {
            circle: false,
            size: RadialSize::Explicit(pct(0.5), px(30.0)),
            position: center(),
        });
        let Geometry::Radial { radius, .. } = g.resolve(BOX, BOX).unwrap().geometry else {
            panic!()
        };
        assert_eq!(radius, (100.0, 30.0));
    }

    #[test]
    fn conic_offsets_are_fractions_of_a_turn() {
        let g = Gradient {
            kind: GradientKind::Conic(Conic {
                from: 30.0,
                position: center(),
            }),
            repeating: false,
            interpolation: Default::default(),
            stops: vec![
                Stop {
                    color: RED,
                    positions: vec![StopPosition::Angle(90.0)],
                    missing: [false; 3],
                },
                Stop {
                    color: BLUE,
                    positions: vec![StopPosition::Length(pct(0.75))],
                    missing: [false; 3],
                },
            ],
        };
        let resolved = g.resolve(BOX, BOX).unwrap();
        let Geometry::Conic {
            center,
            from,
            radius,
        } = resolved.geometry
        else {
            panic!()
        };
        assert_eq!((center, from), ((110.0, 70.0), 30.0));
        assert!(close(radius, 100.0f32.hypot(50.0)));
        assert!(close(resolved.stops[0].offset, 0.25) && close(resolved.stops[1].offset, 0.75));
    }

    #[test]
    fn an_empty_box_has_no_gradient() {
        let g = linear(
            LinearDirection::default(),
            vec![stop(RED, &[]), stop(BLUE, &[])],
        );
        assert!(g.resolve(BoxSize { width: 0.0, ..BOX }, BOX).is_none());
    }

    #[test]
    fn shorthand() {
        let parse = |css: &str| {
            let mut parser = Parser::new(css);
            BackgroundShorthand::from_css_property_value(&mut parser).ok()
        };
        let s = parse("red linear-gradient(blue, green)").unwrap();
        assert_eq!(s.images.len(), 1);
        let s = parse("linear-gradient(blue, green), radial-gradient(red, blue) #123").unwrap();
        assert_eq!(s.images.len(), 2);
        assert!(
            parse("#123, linear-gradient(blue, green)").is_none(),
            "only the last layer has a colour"
        );
        assert!(parse("red blue").is_none());
        let s = parse("#abc").unwrap();
        assert_eq!(s.images, vec![Image::None]);
    }
}
