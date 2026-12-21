use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub};
use std::sync::Arc;

use super::specified::{
    self, ApplyToComputedValues, AutoBool, BorderStyle, ComputedValue, MathFamily, MathOperatorForm,
};
pub use super::specified::{
    BookmarkLabel, BookmarkLevel, BookmarkState, BoxSizing, Break, BreakInside, Clear,
    ContentAlignment, Display, FlexDirection, FlexWrap, Float, FloatReference, FontFamily,
    FontStyle, FootnotePolicy, GridAutoFlow, GridPlacement, ItemAlignment, MathDepth, MathShift,
    MathStyle, Percentage, PositionSpec, SelfAlignment, TableLayout, TextAlign,
};

pub use cssparser_color::Color;

/// The sRGB colour a CSS colour is painted with, see [`super::color`].
pub use super::color::color_to_paint;

/// An sRGB colour with 8 bits per channel and an alpha channel.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub struct SrgbColor {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub alpha: u8,
}

/// An RGB space with an ICC profile of its own, written to the PDF when a colour is authored in it
/// (`color(display-p3 …)` and the like) and fits inside of it.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum IccSpace {
    SrgbLinear,
    DisplayP3,
    DisplayP3Linear,
    A98Rgb,
    ProphotoRgb,
    Rec2020,
}

/// A colour in one of the [`IccSpace`]s, with the encoded components from 0 to 1 and an alpha
/// channel. The components are kept as their bits, so that colours can be compared and hashed.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct IccColor {
    pub space: IccSpace,
    red: u32,
    green: u32,
    blue: u32,
    pub alpha: u8,
}

impl IccColor {
    pub fn new(space: IccSpace, red: f32, green: f32, blue: f32, alpha: u8) -> Self {
        IccColor {
            space,
            red: red.to_bits(),
            green: green.to_bits(),
            blue: blue.to_bits(),
            alpha,
        }
    }

    /// The encoded red, green and blue.
    pub fn components(self) -> [f32; 3] {
        [
            f32::from_bits(self.red),
            f32::from_bits(self.green),
            f32::from_bits(self.blue),
        ]
    }
}

/// A colour as CIE XYZ (D65, Y of 1 for the white), which holds every colour there is, with an
/// alpha channel. The components are kept as their bits, like those of [`IccColor`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct XyzColor {
    x: u32,
    y: u32,
    z: u32,
    pub alpha: u8,
}

impl XyzColor {
    pub fn new(x: f32, y: f32, z: f32, alpha: u8) -> Self {
        XyzColor {
            x: x.to_bits(),
            y: y.to_bits(),
            z: z.to_bits(),
            alpha,
        }
    }

    /// X, Y and Z.
    pub fn components(self) -> [f32; 3] {
        [
            f32::from_bits(self.x),
            f32::from_bits(self.y),
            f32::from_bits(self.z),
        ]
    }
}

/// A colour that is painted, in the space that it was written in (so that the PDF can say it).
///
/// A colour of `rgb()`, `hsl()`, `hwb()`, a hex code or a name is sRGB (a device colour in the PDF,
/// which is sRGB for the page). One of `color()` in a space with a profile of its own is in that space
/// if it fits in it. One of `lab()`, `lch()`, `xyz` and the one of `oklab()` or `oklch()` that sRGB
/// cannot hold, and every colour that is out of the space it was written in, is CIE XYZ, which holds
/// every colour (the PDF writes it as CIELAB). The colour has no channels to read: a consumer that can
/// paint every case matches on them, and one that only has sRGB has to call
/// [`PaintColor::clip_to_srgb`], which says what it does to the colours that sRGB cannot hold.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum PaintColor {
    Srgb(SrgbColor),
    Icc(IccColor),
    Xyz(XyzColor),
}

impl Default for PaintColor {
    fn default() -> Self {
        PaintColor::transparent()
    }
}

impl PaintColor {
    pub const fn srgb(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        PaintColor::Srgb(SrgbColor {
            red,
            green,
            blue,
            alpha,
        })
    }

    pub const fn transparent() -> Self {
        PaintColor::srgb(0, 0, 0, 0)
    }

    /// The opacity of the colour, from 0 to 255.
    pub const fn alpha(self) -> u8 {
        match self {
            PaintColor::Srgb(color) => color.alpha,
            PaintColor::Icc(color) => color.alpha,
            PaintColor::Xyz(color) => color.alpha,
        }
    }

    /// The same colour with another alpha channel.
    pub fn with_alpha(self, alpha: u8) -> Self {
        match self {
            PaintColor::Srgb(color) => PaintColor::Srgb(SrgbColor { alpha, ..color }),
            PaintColor::Icc(color) => PaintColor::Icc(IccColor { alpha, ..color }),
            PaintColor::Xyz(color) => PaintColor::Xyz(XyzColor { alpha, ..color }),
        }
    }

    /// The colour as sRGB channels that are outside of 0 to 1 for a colour that sRGB cannot hold, and
    /// the alpha from 0 to 1: nothing is lost (see [`PaintColor::from_extended_srgb`]).
    pub fn to_extended_srgb(self) -> [f32; 4] {
        super::color::to_extended_srgb(self)
    }

    /// The colour with these extended sRGB channels and this alpha (0 to 1): sRGB if it fits, else a
    /// wider space.
    pub fn from_extended_srgb(rgb: [f32; 3], alpha: f32) -> Self {
        super::color::from_extended_srgb(rgb, alpha)
    }

    /// CIE XYZ (D65) of extended sRGB channels.
    pub fn xyz_of_extended_srgb(rgb: [f32; 3]) -> [f32; 3] {
        super::color::extended_srgb_to_xyz(rgb)
    }

    /// The colour as CIE XYZ (D65, Y of 1 for the white), whatever space it is in.
    pub fn to_xyz(self) -> [f32; 3] {
        super::color::paint_to_xyz(self)
    }

    /// The colour in sRGB, the nearest one that fits if it has none: the channels of a colour
    /// outside of the gamut are clipped to the range. This loses the colour; use it only where
    /// nothing but sRGB can be painted, and where the colour is painted by the PDF writer match
    /// on the cases instead.
    pub fn clip_to_srgb(self) -> SrgbColor {
        match self {
            PaintColor::Srgb(color) => color,
            PaintColor::Icc(color) => super::color::icc_to_srgb_clipped(color),
            PaintColor::Xyz(color) => super::color::xyz_to_srgb_clipped(color),
        }
    }

    /// The colour in sRGB for a painter that has nothing else: a colour that sRGB cannot hold is
    /// gamut mapped (CSS Color 4, 13.2: the chroma is reduced in OKLCH, which keeps the hue and the
    /// lightness), where [`PaintColor::clip_to_srgb`] clips the channels.
    pub fn map_to_srgb(self) -> SrgbColor {
        match self {
            PaintColor::Srgb(color) => color,
            PaintColor::Icc(color) => super::color::icc_to_srgb_mapped(color),
            PaintColor::Xyz(color) => super::color::xyz_to_srgb_mapped(color),
        }
    }
}

/// An opaque sRGB color.
pub fn opaque(red: u8, green: u8, blue: u8) -> Color {
    Color::Rgba(cssparser_color::RgbaLegacy::new(red, green, blue, 1.0))
}

pub type CssFloat = f32;

/// The font sizes that lengths are relative to: `em` is the font size of the element (of its
/// parent for `font-size` itself), `rem` that of the root element.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct FontSizes {
    pub font: PixelLength,
    pub root: PixelLength,
    /// The x-height and the advance of `0` as fractions of the em (`ex` and `ch`).
    pub ex_ratio: f32,
    pub ch_ratio: f32,
    /// The page area, for `vw`, `vh`, `vmin` and `vmax`.
    pub viewport: (PixelLength, PixelLength),
    /// Whether the lines of the element run vertically (`vi` is the height, `vb` the width).
    pub vertical: bool,
}

impl FontSizes {
    /// The sizes that lengths in the style of an element are relative to.
    pub fn of(style: &ComputedValues) -> Self {
        FontSizes {
            vertical: style.text.writing_mode != specified::WritingMode::HorizontalTb,
            ..FontSizes::new(&style.font, &style.sizing)
        }
    }
}

thread_local! {
    static VIEWPORT: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((793.7, 1123.0)) };
}

/// The size of the page area that `vw`, `vh`, `vmin` and `vmax` are relative to.
pub fn viewport() -> (PixelLength, PixelLength) {
    let (width, height) = VIEWPORT.with(|viewport| viewport.get());
    (PixelLength(width), PixelLength(height))
}

/// Sets the size of the page area that `vw`, `vh`, `vmin` and `vmax` are relative to.
pub fn set_viewport(width: f32, height: f32) {
    VIEWPORT.with(|viewport| viewport.set((width.max(0.0), height.max(0.0))));
}

impl FontSizes {
    /// The sizes of the font `font` at the size of `sizing`, in horizontal lines.
    pub fn new(font: &Font, sizing: &FontSizing) -> Self {
        let (ex_ratio, ch_ratio) = crate::layout::text::font::unit_metric_ratios(font);
        let (vw, vh) = VIEWPORT.with(|viewport| viewport.get());
        FontSizes {
            font: sizing.font_size,
            root: sizing.root_font_size,
            ex_ratio,
            ch_ratio,
            viewport: (PixelLength(vw), PixelLength(vh)),
            vertical: false,
        }
    }
}

/// A CSS pixel length stored in signed sixteenths of a pixel.
#[repr(transparent)]
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
pub struct PixelLength {
    subpixels: i32,
}

/// Constructs a pixel length from a CSS pixel value.
#[allow(non_snake_case)]
pub const fn PixelLength(px: CssFloat) -> PixelLength {
    PixelLength::from_px(px)
}

impl std::fmt::Debug for PixelLength {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("PixelLength")
            .field(&self.to_px())
            .finish()
    }
}

impl PixelLength {
    pub const SUBPIXELS_PER_PX: i32 = 16;
    pub const ZERO: Self = Self::from_subpixels(0);
    pub const ONE: Self = Self::from_subpixels(Self::SUBPIXELS_PER_PX);

    pub const fn from_subpixels(subpixels: i32) -> Self {
        Self { subpixels }
    }

    pub const fn to_subpixels(self) -> i32 {
        self.subpixels
    }

    /// Rounds to the nearest subpixel, with ties away from zero and saturation at the range limits.
    pub const fn from_px(px: f32) -> Self {
        let scaled = px as f64 * Self::SUBPIXELS_PER_PX as f64;
        let rounded = if scaled < 0.0 {
            scaled - 0.5
        } else {
            scaled + 0.5
        };
        Self::from_subpixels(rounded as i32)
    }

    pub const fn to_px(self) -> f32 {
        self.subpixels as f32 / Self::SUBPIXELS_PER_PX as f32
    }

    pub fn from_pt(pt: f32) -> Self {
        Self::from_px(pt / 0.75)
    }

    pub(crate) fn to_px_f64(self) -> f64 {
        f64::from(self.subpixels) / f64::from(Self::SUBPIXELS_PER_PX)
    }

    pub fn to_pt(self) -> f32 {
        self.to_px() * 0.75
    }

    pub fn abs(self) -> Self {
        Self::from_subpixels(self.subpixels.saturating_abs())
    }

    /// Scales by an integer ratio with a nonzero denominator, rounding once after multiplication.
    pub fn scale_ratio(self, numerator: i32, denominator: i32) -> Self {
        Self::from_ratio(
            i64::from(self.subpixels) * i64::from(numerator),
            i64::from(denominator),
        )
    }

    pub(crate) fn from_ratio(numerator: i64, denominator: i64) -> Self {
        let quotient = numerator / denominator;
        let remainder = numerator % denominator;
        let rounded = if remainder.abs() >= (denominator.abs() + 1) / 2 {
            quotient + numerator.signum() * denominator.signum()
        } else {
            quotient
        };
        Self::from_wide_subpixels(rounded)
    }

    fn from_wide_subpixels(subpixels: i64) -> Self {
        Self::from_subpixels(subpixels.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
    }

    // Decode the CSS number as a binary rational before multiplying in subpixels.
    fn scale(self, factor: f32) -> Self {
        let bits = factor.to_bits();
        let exponent = ((bits >> 23) & 0xff) as i32;
        let fraction = bits & 0x7f_ffff;
        if exponent == 0 || self == Self::ZERO || factor.is_nan() {
            return Self::ZERO;
        }
        let mantissa = i64::from(fraction | 0x80_0000);
        let mantissa = if bits >> 31 == 0 { mantissa } else { -mantissa };
        let product = i64::from(self.subpixels) * mantissa;
        match exponent - 150 {
            shift if shift >= 8 => {
                Self::from_subpixels(if product < 0 { i32::MIN } else { i32::MAX })
            }
            shift if shift >= 0 => Self::from_wide_subpixels(product << shift),
            shift if shift <= -63 => Self::ZERO,
            shift => {
                let fractional_bits = -shift;
                let half = 1_i64 << (fractional_bits - 1);
                let rounded = (product.abs() + half) >> fractional_bits;
                Self::from_wide_subpixels(if product < 0 { -rounded } else { rounded })
            }
        }
    }

    #[inline]
    pub fn from_val_unit(val: f32, unit: super::specified::Unit, sizes: FontSizes) -> Self {
        use super::specified::Unit;

        match unit {
            Unit::Px => Self::from_px(val),
            Unit::Cm => Self::from_val_unit(val / 2.54, Unit::In, sizes),
            Unit::Pt => Self::from_pt(val),
            Unit::Pc => Self::from_val_unit(val * 12.0, Unit::Pt, sizes),
            Unit::Em => val * sizes.font,
            Unit::Rem => val * sizes.root,
            Unit::Ex => (val * sizes.ex_ratio) * sizes.font,
            Unit::Ch => (val * sizes.ch_ratio) * sizes.font,
            Unit::Vw => (val * 0.01) * sizes.viewport.0,
            Unit::Vh => (val * 0.01) * sizes.viewport.1,
            Unit::Vi if sizes.vertical => Self::from_val_unit(val, Unit::Vh, sizes),
            Unit::Vi => Self::from_val_unit(val, Unit::Vw, sizes),
            Unit::Vb if sizes.vertical => Self::from_val_unit(val, Unit::Vw, sizes),
            Unit::Vb => Self::from_val_unit(val, Unit::Vh, sizes),
            Unit::Vmin => (val * 0.01) * sizes.viewport.0.min(sizes.viewport.1),
            Unit::Vmax => (val * 0.01) * sizes.viewport.0.max(sizes.viewport.1),
            Unit::Mm => Self::from_val_unit(0.1 * val, Unit::Cm, sizes),
            Unit::In => Self::from_val_unit(val * 72.0, Unit::Pt, sizes),
        }
    }
}

impl Add for PixelLength {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self::from_subpixels(self.subpixels.saturating_add(other.subpixels))
    }
}

impl AddAssign for PixelLength {
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl Sub for PixelLength {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        Self::from_subpixels(self.subpixels.saturating_sub(other.subpixels))
    }
}

impl std::ops::SubAssign for PixelLength {
    fn sub_assign(&mut self, other: Self) {
        *self = *self - other;
    }
}

impl Neg for PixelLength {
    type Output = Self;
    fn neg(self) -> Self {
        Self::from_subpixels(self.subpixels.saturating_neg())
    }
}

impl Mul<Percentage> for PixelLength {
    type Output = Self;
    fn mul(self, other: Percentage) -> Self {
        self.scale(other.0)
    }
}

impl Mul<f32> for PixelLength {
    type Output = Self;
    fn mul(self, other: f32) -> Self {
        self.scale(other)
    }
}

impl Mul<PixelLength> for f32 {
    type Output = PixelLength;
    fn mul(self, other: PixelLength) -> PixelLength {
        other.scale(self)
    }
}

impl Mul for PixelLength {
    type Output = Self;
    fn mul(self, other: Self) -> Self {
        self.scale_ratio(other.subpixels, Self::SUBPIXELS_PER_PX)
    }
}

impl Div<f32> for PixelLength {
    type Output = Self;
    fn div(self, other: f32) -> Self {
        self.scale(other.recip())
    }
}

impl Div<i32> for PixelLength {
    type Output = Self;
    fn div(self, other: i32) -> Self {
        self.scale_ratio(1, other)
    }
}

/// A length, a percentage or a combination of both using `calc`.
///
/// See
/// [https://drafts.csswg.org/css-values-4/#typedef-length-percentage]
/// (https://drafts.csswg.org/css-values-4/#typedef-length-percentage).
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum LengthPercentage {
    PixelLength(PixelLength),
    Percentage(Percentage),
    /// `length + percentage`, the computed value of a math function such as `calc(100% - 2em)`.
    Both {
        length: PixelLength,
        percentage: Percentage,
    },
    /// Any other math function with a percentage, such as `min(100%, 40em)`, or a sum that is
    /// clamped to the range of its property (`padding: calc(50% - 10px)` is not negative). Its
    /// lengths are in pixels.
    Calc(super::calc::Calc),
}

impl Default for LengthPercentage {
    fn default() -> Self {
        LengthPercentage::PixelLength(PixelLength::default())
    }
}

impl From<PixelLength> for LengthPercentage {
    fn from(px: PixelLength) -> LengthPercentage {
        LengthPercentage::PixelLength(px)
    }
}

impl From<Percentage> for LengthPercentage {
    fn from(percent: Percentage) -> LengthPercentage {
        LengthPercentage::Percentage(percent)
    }
}

impl LengthPercentage {
    /// If the `LengthPercentage` contains an absolute length, return it.
    pub fn length(&self) -> Option<PixelLength> {
        match self {
            LengthPercentage::PixelLength(length) | LengthPercentage::Both { length, .. } => {
                Some(*length)
            }
            _ => None,
        }
    }

    /// If the `LengthPercentage` contains a percentage, return it.
    pub fn percentage(&self) -> Option<Percentage> {
        match self {
            LengthPercentage::Percentage(percentage)
            | LengthPercentage::Both { percentage, .. } => Some(*percentage),
            _ => None,
        }
    }

    pub fn absolute(self, container_size: PixelLength) -> PixelLength {
        match self {
            LengthPercentage::PixelLength(len) => len,
            LengthPercentage::Percentage(percentage) => container_size * percentage,
            LengthPercentage::Both { length, percentage } => length + container_size * percentage,
            LengthPercentage::Calc(calc) => PixelLength(calc.resolve(container_size.to_px())),
        }
    }

    /// The value with no size for percentages to refer to: the length, with percentages as 0.
    pub fn without_percentages(self) -> PixelLength {
        self.absolute(PixelLength(0.0))
    }

    /// `100% - self`, the offset from the far edge of a box (`background-position: right 10px`).
    pub fn complement(self) -> LengthPercentage {
        match self {
            LengthPercentage::PixelLength(length) => LengthPercentage::Both {
                length: -length,
                percentage: Percentage(1.0),
            },
            LengthPercentage::Percentage(Percentage(p)) => {
                LengthPercentage::Percentage(Percentage(1.0 - p))
            }
            LengthPercentage::Both {
                length,
                percentage: Percentage(p),
            } => LengthPercentage::Both {
                length: -length,
                percentage: Percentage(1.0 - p),
            },
            LengthPercentage::Calc(calc) => LengthPercentage::Calc(calc.complement()),
        }
    }
}

impl super::ComputedValue<specified::QuantityOrPercentage> for LengthPercentage {
    fn from_specified(
        spec: &super::specified::QuantityOrPercentage,
        style: &ComputedValues,
    ) -> Self {
        use super::specified::{Quantity, QuantityOrPercentage};
        match spec {
            QuantityOrPercentage::Quantity(Quantity { value, unit }) => {
                LengthPercentage::PixelLength(PixelLength::from_val_unit(
                    *value,
                    *unit,
                    FontSizes::of(style),
                ))
            }
            QuantityOrPercentage::Percentage(percentage) => (*percentage).into(),
            QuantityOrPercentage::Calc(calc) => calc.computed(style),
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Padding {
    Length(LengthPercentage),
    /// The MathML UA default depends on the cell's position in the rendered table.
    MathCell,
}

impl Default for Padding {
    fn default() -> Self {
        Self::Length(LengthPercentage::default())
    }
}

impl From<PixelLength> for Padding {
    fn from(px: PixelLength) -> Self {
        Self::Length(px.into())
    }
}

impl ComputedValue<specified::QuantityOrPercentage> for Padding {
    fn from_specified(value: &specified::QuantityOrPercentage, style: &ComputedValues) -> Self {
        Self::Length(LengthPercentage::from_specified(value, style))
    }
}

impl Padding {
    pub fn length_percentage(self) -> LengthPercentage {
        match self {
            Self::Length(value) => value,
            Self::MathCell => LengthPercentage::default(),
        }
    }

    pub fn absolute(self, container_size: PixelLength) -> PixelLength {
        self.length_percentage().absolute(container_size)
    }

    pub(crate) fn for_math(self, default: f32) -> f32 {
        match self {
            Self::MathCell => default,
            Self::Length(value) => value.without_percentages().to_px(),
        }
    }
}

/// Used as the computed value for `width`.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum GenericSize {
    LengthPercentage(LengthPercentage),
    Auto,
    /// A sizing keyword of `width` and `height`.
    Keyword(SizingKeyword),
}

/// `min-content`, `max-content`, `fit-content` and `stretch`.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum SizingKeyword {
    MinContent,
    MaxContent,
    FitContent,
    Stretch,
}

impl GenericSize {
    pub fn zero() -> Self {
        GenericSize::LengthPercentage(LengthPercentage::from(PixelLength(0.0)))
    }
}

impl Default for GenericSize {
    fn default() -> Self {
        GenericSize::Auto
    }
}

impl From<PixelLength> for GenericSize {
    fn from(px: PixelLength) -> GenericSize {
        GenericSize::LengthPercentage(px.into())
    }
}

impl From<Percentage> for GenericSize {
    fn from(percent: Percentage) -> GenericSize {
        GenericSize::LengthPercentage(percent.into())
    }
}

impl super::ComputedValue<specified::AutoOrQuantityOrPercentage> for GenericSize {
    fn from_specified(
        spec: &specified::AutoOrQuantityOrPercentage,
        style: &ComputedValues,
    ) -> Self {
        match spec {
            specified::AutoOrQuantityOrPercentage::Auto => GenericSize::Auto,
            specified::AutoOrQuantityOrPercentage::Percentage(percentage) => (*percentage).into(),
            specified::AutoOrQuantityOrPercentage::Calc(calc) => {
                GenericSize::LengthPercentage(calc.computed(style))
            }
            specified::AutoOrQuantityOrPercentage::Quantity(specified::Quantity {
                value,
                unit,
            }) => GenericSize::LengthPercentage(LengthPercentage::PixelLength(
                PixelLength::from_val_unit(*value, *unit, FontSizes::of(style)),
            )),
        }
    }
}

impl super::ComputedValue<specified::SizeValue> for GenericSize {
    fn from_specified(spec: &specified::SizeValue, style: &ComputedValues) -> Self {
        use specified::SizeValue;
        match *spec {
            SizeValue::Auto => GenericSize::Auto,
            SizeValue::MinContent => GenericSize::Keyword(SizingKeyword::MinContent),
            SizeValue::MaxContent => GenericSize::Keyword(SizingKeyword::MaxContent),
            SizeValue::FitContent => GenericSize::Keyword(SizingKeyword::FitContent),
            SizeValue::Stretch => GenericSize::Keyword(SizingKeyword::Stretch),
            SizeValue::Percentage(percentage) => percentage.into(),
            SizeValue::Calc(calc) => GenericSize::LengthPercentage(calc.computed(style)),
            SizeValue::Quantity(quantity) => <GenericSize as super::ComputedValue<
                specified::AutoOrQuantityOrPercentage,
            >>::from_specified(
                &specified::AutoOrQuantityOrPercentage::Quantity(quantity),
                style,
            ),
        }
    }
}

/// `row-gap` and `column-gap` reuse [`GenericSize`], where `Auto` stands for the keyword `normal`.
impl super::ComputedValue<specified::Gap> for GenericSize {
    fn from_specified(spec: &specified::Gap, style: &ComputedValues) -> Self {
        match spec {
            specified::Gap::Normal => GenericSize::Auto,
            specified::Gap::Percentage(percentage) => (*percentage).into(),
            specified::Gap::Calc(calc) => GenericSize::LengthPercentage(calc.computed(style)),
            specified::Gap::Quantity(specified::Quantity { value, unit }) => {
                GenericSize::LengthPercentage(LengthPercentage::PixelLength(
                    PixelLength::from_val_unit(*value, *unit, FontSizes::of(style)),
                ))
            }
        }
    }
}

/// The computed value of `column-width`.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub enum ColumnWidth {
    #[default]
    Auto,
    Length(PixelLength),
}

impl super::ComputedValue<specified::ColumnWidth> for ColumnWidth {
    fn from_specified(spec: &specified::ColumnWidth, style: &ComputedValues) -> Self {
        match spec {
            specified::ColumnWidth::Auto => ColumnWidth::Auto,
            specified::ColumnWidth::Calc(calc) => ColumnWidth::Length(calc.to_px(style)),
            specified::ColumnWidth::Quantity(specified::Quantity { value, unit }) => {
                ColumnWidth::Length(PixelLength::from_val_unit(
                    *value,
                    *unit,
                    FontSizes::of(style),
                ))
            }
        }
    }
}

/// `max-width` and `max-height` reuse [`GenericSize`], where `Auto` stands for the keyword `none`
/// (no limit).
impl super::ComputedValue<specified::NoneOrQuantityOrPercentage> for GenericSize {
    fn from_specified(
        spec: &specified::NoneOrQuantityOrPercentage,
        style: &ComputedValues,
    ) -> Self {
        match spec {
            specified::NoneOrQuantityOrPercentage::None => GenericSize::Auto,
            specified::NoneOrQuantityOrPercentage::Percentage(percentage) => (*percentage).into(),
            specified::NoneOrQuantityOrPercentage::Calc(calc) => {
                GenericSize::LengthPercentage(calc.computed(style))
            }
            specified::NoneOrQuantityOrPercentage::Quantity(specified::Quantity {
                value,
                unit,
            }) => GenericSize::LengthPercentage(LengthPercentage::PixelLength(
                PixelLength::from_val_unit(*value, *unit, FontSizes::of(style)),
            )),
        }
    }
}

impl GenericSize {
    pub fn absolute(self, if_auto: PixelLength, container_size: PixelLength) -> PixelLength {
        match self {
            GenericSize::Auto | GenericSize::Keyword(_) => if_auto,
            GenericSize::LengthPercentage(lp) => lp.absolute(container_size),
        }
    }
}

/// The margins of a box, apart from the other box properties because they are set the most.
/// These properties are _not_ inherited.
#[derive(Debug, Clone)]
pub struct Margin {
    pub margin_top: GenericSize,
    pub margin_bottom: GenericSize,
    pub margin_left: GenericSize,
    pub margin_right: GenericSize,
}

/// The style struct containing properties related to positioning
/// of boxes.
///
/// These properties are _not_ inherited.
#[derive(Debug, Clone)]
pub struct Position {
    pub width: GenericSize,
    pub height: GenericSize,
    pub min_width: GenericSize,
    /// `Auto` means `none`.
    pub max_width: GenericSize,
    pub min_height: GenericSize,
    /// `Auto` means `none`.
    pub max_height: GenericSize,
    pub top: GenericSize,
    pub right: GenericSize,
    pub bottom: GenericSize,
    pub left: GenericSize,
    /// The radius of the corners of the border edge. Percentages refer to the border box.
    pub border_top_left_radius: LengthPercentage,
    pub border_top_right_radius: LengthPercentage,
    pub border_bottom_right_radius: LengthPercentage,
    pub border_bottom_left_radius: LengthPercentage,
    pub padding_top: Padding,
    pub padding_bottom: Padding,
    pub padding_left: Padding,
    pub padding_right: Padding,
    pub border_top_width: PixelLength,
    pub border_bottom_width: PixelLength,
    pub border_left_width: PixelLength,
    pub border_right_width: PixelLength,
    pub border_top_style: BorderStyle,
    pub border_bottom_style: BorderStyle,
    pub border_left_style: BorderStyle,
    pub border_right_style: BorderStyle,
    pub border_top_color: Color,
    pub border_bottom_color: Color,
    pub border_left_color: Color,
    pub border_right_color: Color,
}

impl Position {
    // The widths are kept as they were computed, which is what `inherit` takes: a style of
    // `none` or `hidden` makes the width that is used 0, but a child that inherits the width
    // (and has a border style) has it (CSS Backgrounds 3, 4.2: "computed value: absolute length;
    // 0 if the border style is none or hidden", which the browsers do only for the used value).
    /// The width of the border at the top that is used: 0 without a (visible) style.
    pub fn used_border_top_width(&self) -> PixelLength {
        if self.border_top_style.is_visible() {
            self.border_top_width
        } else {
            PixelLength::default()
        }
    }
    pub fn used_border_bottom_width(&self) -> PixelLength {
        if self.border_bottom_style.is_visible() {
            self.border_bottom_width
        } else {
            PixelLength::default()
        }
    }
    pub fn used_border_left_width(&self) -> PixelLength {
        if self.border_left_style.is_visible() {
            self.border_left_width
        } else {
            PixelLength::default()
        }
    }
    pub fn used_border_right_width(&self) -> PixelLength {
        if self.border_right_style.is_visible() {
            self.border_right_width
        } else {
            PixelLength::default()
        }
    }
}

impl Default for Margin {
    fn default() -> Self {
        Margin {
            margin_top: GenericSize::zero(),
            margin_bottom: GenericSize::zero(),
            margin_left: GenericSize::zero(),
            margin_right: GenericSize::zero(),
        }
    }
}

impl Default for Position {
    fn default() -> Self {
        Position {
            width: GenericSize::Auto,
            height: GenericSize::Auto,
            min_width: GenericSize::Auto,
            max_width: GenericSize::Auto,
            min_height: GenericSize::Auto,
            max_height: GenericSize::Auto,
            top: GenericSize::Auto,
            right: GenericSize::Auto,
            bottom: GenericSize::Auto,
            left: GenericSize::Auto,
            border_top_left_radius: LengthPercentage::default(),
            border_top_right_radius: LengthPercentage::default(),
            border_bottom_right_radius: LengthPercentage::default(),
            border_bottom_left_radius: LengthPercentage::default(),
            padding_top: Padding::default(),
            padding_bottom: Padding::default(),
            padding_left: Padding::default(),
            padding_right: Padding::default(),
            border_top_width: PixelLength::default(),
            border_bottom_width: PixelLength::default(),
            border_left_width: PixelLength::default(),
            border_right_width: PixelLength::default(),
            border_top_style: BorderStyle::default(),
            border_bottom_style: BorderStyle::default(),
            border_left_style: BorderStyle::default(),
            border_right_style: BorderStyle::default(),
            border_top_color: Color::CurrentColor,
            border_bottom_color: Color::CurrentColor,
            border_left_color: Color::CurrentColor,
            border_right_color: Color::CurrentColor,
        }
    }
}

impl Position {
    /// The initial values for an element, shared by all elements until a declaration changes
    /// them. The initial border width is `medium`, which only counts where there is a border
    /// style (see `Position::used_border_top_width`); boxes that are not made from elements
    /// have none.
    fn element_initial() -> Arc<Position> {
        static INITIAL: std::sync::OnceLock<Arc<Position>> = std::sync::OnceLock::new();
        INITIAL
            .get_or_init(|| {
                Arc::new(Position {
                    border_top_width: PixelLength(3.0),
                    border_bottom_width: PixelLength(3.0),
                    border_left_width: PixelLength(3.0),
                    border_right_width: PixelLength(3.0),
                    ..Default::default()
                })
            })
            .clone()
    }
}

use std::convert::{AsMut, AsRef};

/// Contains the style structs and encompasses all the style information for
/// an element.
#[derive(Debug, Clone)]
pub struct ComputedValues {
    pub box_: Arc<Box>,
    pub layout: Arc<LayoutModes>,
    pub generated: Arc<GeneratedContent>,
    pub effects: Arc<Effects>,
    pub margin: Arc<Margin>,
    pub position: Arc<Position>,
    pub font: Arc<Font>,
    pub sizing: Arc<FontSizing>,
    pub appearance: Arc<Appearance>,
    pub text: Arc<Text>,
    pub background: Arc<Background>,
    pub page: Arc<Page>,
    pub math: Arc<Math>,
    /// The custom properties (`--name`), which are inherited.
    pub custom: Arc<super::custom::CustomProperties>,
}

/// The default values share one set of style structs: an element allocates a style struct only
/// when a declaration changes it (`Arc::make_mut` copies a shared struct on the first write).
impl Default for ComputedValues {
    fn default() -> Self {
        static DEFAULT: std::sync::OnceLock<ComputedValues> = std::sync::OnceLock::new();
        DEFAULT
            .get_or_init(|| ComputedValues {
                box_: Arc::new(Box::default()),
                layout: Arc::new(LayoutModes::default()),
                generated: Arc::new(GeneratedContent::default()),
                effects: Arc::new(Effects::default()),
                margin: Arc::new(Margin::default()),
                position: Arc::new(Position::default()),
                font: Arc::new(Font::default()),
                sizing: Arc::new(FontSizing::default()),
                appearance: Arc::new(Appearance::default()),
                text: Arc::new(Text::default()),
                background: Arc::new(Background::default()),
                page: Arc::new(Page::default()),
                math: Arc::new(Math::default()),
                custom: Arc::new(Default::default()),
            })
            .clone()
    }
}

impl AsRef<Box> for ComputedValues {
    fn as_ref(&self) -> &Box {
        &self.box_
    }
}
impl AsMut<Box> for ComputedValues {
    fn as_mut(&mut self) -> &mut Box {
        Arc::make_mut(&mut self.box_)
    }
}
impl AsRef<Position> for ComputedValues {
    fn as_ref(&self) -> &Position {
        &self.position
    }
}
impl AsMut<Position> for ComputedValues {
    fn as_mut(&mut self) -> &mut Position {
        Arc::make_mut(&mut self.position)
    }
}
impl AsRef<Font> for ComputedValues {
    fn as_ref(&self) -> &Font {
        &self.font
    }
}
impl AsMut<Font> for ComputedValues {
    fn as_mut(&mut self) -> &mut Font {
        Arc::make_mut(&mut self.font)
    }
}
impl AsRef<LayoutModes> for ComputedValues {
    fn as_ref(&self) -> &LayoutModes {
        &self.layout
    }
}
impl AsMut<LayoutModes> for ComputedValues {
    fn as_mut(&mut self) -> &mut LayoutModes {
        Arc::make_mut(&mut self.layout)
    }
}
impl AsRef<GeneratedContent> for ComputedValues {
    fn as_ref(&self) -> &GeneratedContent {
        &self.generated
    }
}
impl AsMut<GeneratedContent> for ComputedValues {
    fn as_mut(&mut self) -> &mut GeneratedContent {
        Arc::make_mut(&mut self.generated)
    }
}
impl AsRef<Effects> for ComputedValues {
    fn as_ref(&self) -> &Effects {
        &self.effects
    }
}
impl AsMut<Effects> for ComputedValues {
    fn as_mut(&mut self) -> &mut Effects {
        Arc::make_mut(&mut self.effects)
    }
}
impl AsRef<Margin> for ComputedValues {
    fn as_ref(&self) -> &Margin {
        &self.margin
    }
}
impl AsMut<Margin> for ComputedValues {
    fn as_mut(&mut self) -> &mut Margin {
        Arc::make_mut(&mut self.margin)
    }
}
impl AsRef<FontSizing> for ComputedValues {
    fn as_ref(&self) -> &FontSizing {
        &self.sizing
    }
}
impl AsMut<FontSizing> for ComputedValues {
    fn as_mut(&mut self) -> &mut FontSizing {
        Arc::make_mut(&mut self.sizing)
    }
}
impl AsRef<Appearance> for ComputedValues {
    fn as_ref(&self) -> &Appearance {
        &self.appearance
    }
}
impl AsMut<Appearance> for ComputedValues {
    fn as_mut(&mut self) -> &mut Appearance {
        Arc::make_mut(&mut self.appearance)
    }
}
impl AsRef<Text> for ComputedValues {
    fn as_ref(&self) -> &Text {
        &self.text
    }
}
impl AsMut<Text> for ComputedValues {
    fn as_mut(&mut self) -> &mut Text {
        Arc::make_mut(&mut self.text)
    }
}
impl AsRef<Background> for ComputedValues {
    fn as_ref(&self) -> &Background {
        &self.background
    }
}
impl AsMut<Background> for ComputedValues {
    fn as_mut(&mut self) -> &mut Background {
        Arc::make_mut(&mut self.background)
    }
}
impl AsRef<Page> for ComputedValues {
    fn as_ref(&self) -> &Page {
        &self.page
    }
}
impl AsMut<Page> for ComputedValues {
    fn as_mut(&mut self) -> &mut Page {
        Arc::make_mut(&mut self.page)
    }
}
impl AsRef<Math> for ComputedValues {
    fn as_ref(&self) -> &Math {
        &self.math
    }
}
impl AsMut<Math> for ComputedValues {
    fn as_mut(&mut self) -> &mut Math {
        Arc::make_mut(&mut self.math)
    }
}

impl ComputedValues {
    /// The addresses of the structs of the style: two styles with the same addresses are equal.
    pub(crate) fn identity(&self) -> [usize; 14] {
        fn address<T>(arc: &Arc<T>) -> usize {
            Arc::as_ptr(arc) as usize
        }
        let ComputedValues {
            box_,
            layout,
            generated,
            effects,
            margin,
            position,
            font,
            sizing,
            appearance,
            text,
            background,
            page,
            math,
            custom,
        } = self;
        [
            address(box_),
            address(layout),
            address(generated),
            address(effects),
            address(margin),
            address(position),
            address(font),
            address(sizing),
            address(appearance),
            address(text),
            address(background),
            address(page),
            address(math),
            address(custom),
        ]
    }

    /// The style of an anonymous block box in a box with this style: it has the font and text
    /// properties of the box, but none of its box model, background or page break properties.
    /// https://www.w3.org/TR/CSS22/visuren.html#anonymous-block-level
    pub fn anonymous_block(&self) -> ComputedValues {
        let initial = ComputedValues::default();
        ComputedValues {
            box_: Arc::new(Box {
                display: Display::Block,
                ..Default::default()
            }),
            layout: initial.layout,
            generated: initial.generated,
            effects: initial.effects,
            margin: initial.margin,
            position: initial.position,
            background: initial.background,
            page: Page::inherited(&self.page),
            font: self.font.clone(),
            sizing: self.sizing.clone(),
            appearance: self.appearance.clone(),
            text: self.text.clone(),
            math: self.math.clone(),
            custom: self.custom.clone(),
        }
    }

    /// Blockifies the outer display type of the box: the children of flex and grid containers
    /// are block-level.
    /// https://www.w3.org/TR/css-display-3/#blockify
    pub fn blockify(&mut self) {
        match self.box_.display {
            Display::Inline | Display::InlineBlock => {
                Arc::make_mut(&mut self.box_).display = Display::Block
            }
            Display::InlineTable => Arc::make_mut(&mut self.box_).display = Display::Table,
            Display::InlineFlex => Arc::make_mut(&mut self.box_).display = Display::Flex,
            Display::InlineGrid => Arc::make_mut(&mut self.box_).display = Display::Grid,
            _ => {}
        }
    }

    fn fixup(&mut self) {
        if !self.layout.column_rule_style.is_visible()
            && self.layout.column_rule_width != PixelLength(0.0)
        {
            Arc::make_mut(&mut self.layout).column_rule_width = PixelLength(0.0);
        }
        // A fixed box is an absolutely positioned box (of the first page), and a sticky one is
        // not moved by scrolling, which a page has none of.
        match self.box_.position {
            PositionSpec::Fixed => Arc::make_mut(&mut self.box_).position = PositionSpec::Absolute,
            PositionSpec::Sticky => Arc::make_mut(&mut self.box_).position = PositionSpec::Relative,
            _ => {}
        }
        // https://www.w3.org/TR/CSS22/visuren.html#dis-pos-flo
        // An absolutely positioned box is always blockified.
        if self.box_.position == PositionSpec::Absolute {
            self.blockify();
        }
        // https://www.w3.org/TR/CSS22/visuren.html#dis-pos-flo
        // A box that is floated beside the text is block-level, too.
        if matches!(self.page.float, Float::Left | Float::Right) {
            let inline_level = matches!(
                self.box_.display,
                Display::Inline
                    | Display::InlineBlock
                    | Display::InlineTable
                    | Display::InlineFlex
                    | Display::InlineGrid
            );
            self.blockify();
            if inline_level {
                Arc::make_mut(&mut self.box_).inline_float = true;
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct StyleBuilder {
    new_values: ComputedValues,
    /// The values of the parent element, for `inherit`.
    parent: ComputedValues,
    is_display_none: bool,
    parent_math_depth: i32,
    parent_math_style: MathStyle,
    parent_font_size: PixelLength,
    /// Set when the winning `font-size` declaration is `math`.
    font_size_is_math: bool,
    math_fonts: Option<Arc<crate::layout::text::font::FontContext>>,
    /// Whether the style is the one of the root element: its font size is the one of `rem`.
    is_root: bool,
}

impl StyleBuilder {
    /// The values of an element that has `all: unset`: inherited properties are inherited, the
    /// others have their initial value.
    pub fn unset_values(parent: &ComputedValues) -> ComputedValues {
        StyleBuilder::new(parent.clone()).new_values
    }

    pub fn new(inherited_values: ComputedValues) -> Self {
        // Here we define which CSS property values are inherited

        let parent_font_size = inherited_values.sizing.font_size;
        let parent = inherited_values.clone();
        let inherited = ComputedValues {
            font: inherited_values.font,
            sizing: inherited_values.sizing,
            appearance: inherited_values.appearance,
            text: inherited_values.text,
            // widows and orphans and the used value of `page` are inherited, the page break
            // properties are not
            page: Page::inherited(&inherited_values.page),
            math: Math::inherited(&inherited_values.math),
            position: Position::element_initial(),
            custom: inherited_values.custom.clone(),
            ..Default::default()
        };
        StyleBuilder {
            parent_math_depth: inherited_values.math.depth(),
            parent_math_style: inherited_values.math.math_style,
            parent_font_size,
            font_size_is_math: false,
            math_fonts: None,
            is_root: false,
            new_values: inherited,
            parent,
            is_display_none: inherited_values.box_.display == Display::None,
        }
    }

    /// HTML header cells center by default when their inherited alignment is `start`.
    pub(crate) fn table_header_alignment(&mut self) {
        if self.parent.text.text_align == specified::TextAlign::Start {
            Arc::make_mut(&mut self.new_values.text).text_align = specified::TextAlign::Center;
        }
    }

    pub(crate) fn math_cell_padding(&mut self) {
        let position = Arc::make_mut(&mut self.new_values.position);
        position.padding_top = Padding::MathCell;
        position.padding_right = Padding::MathCell;
        position.padding_bottom = Padding::MathCell;
        position.padding_left = Padding::MathCell;
    }

    /// The style of the root element of the document: its font size is the one of `rem`, for
    /// the element itself too (a `font-size` in `rem` of the root refers to the initial one).
    pub fn root(mut self) -> Self {
        self.is_root = true;
        self
    }

    pub(crate) fn with_math_fonts(&mut self, fonts: Arc<crate::layout::text::font::FontContext>) {
        self.math_fonts = Some(fonts);
    }

    /// Resolves `math-depth` relative to the parent element.
    ///
    /// `auto-add` adds 1 if the *inherited* `math-style` is `compact` (inline),
    /// and 0 otherwise.
    fn resolve_math_depth(&mut self) {
        let resolved = match self.new_values.math.math_depth {
            MathDepth::AutoAdd => self
                .parent_math_depth
                .saturating_add(i32::from(self.parent_math_style == MathStyle::Compact)),
            MathDepth::Add(n) => self.parent_math_depth.saturating_add(n),
            MathDepth::Absolute(n) => n,
        };
        if self.new_values.math.math_depth != MathDepth::Absolute(resolved) {
            AsMut::<Math>::as_mut(&mut self.new_values).math_depth = MathDepth::Absolute(resolved);
        }
    }

    pub fn add_declaration(&mut self, decl: &specified::PropertyDeclaration<'_>) {
        if let specified::PropertyDeclaration::Font(font) = decl {
            match font {
                specified::Font::FontSize(size) => {
                    self.font_size_is_math = matches!(size, specified::FontSize::Math);
                }
                specified::Font::Font(shorthand) => {
                    self.font_size_is_math = matches!(shorthand.size(), specified::FontSize::Math);
                }
                _ => {}
            }
        }
        if let specified::PropertyDeclaration::CssWide(css_wide) = decl {
            if css_wide.resets_property("font-size") {
                self.font_size_is_math = false;
            }
            css_wide.apply(&mut self.new_values, &self.parent);
        } else {
            decl.apply_to(&mut self.new_values);
        }
        self.update_root_font_size();
    }

    /// Applies the declarations of the cascade, in the order of its priority. The lengths in `em`
    /// are relative to the font size that the cascade ends up with, wherever the declaration of
    /// the font size is: only the font size itself is relative to the one of the parent.
    pub fn apply_cascade<'a>(
        &mut self,
        declarations: impl Iterator<Item = &'a specified::PropertyDeclaration<'a>> + Clone,
    ) {
        use specified::PropertyDeclaration as Declaration;
        let is_custom = |decl: &&Declaration| matches!(decl, Declaration::Custom(_));
        let is_unparsed = |decl: &&Declaration| matches!(decl, Declaration::Unparsed(_));
        if !declarations
            .clone()
            .any(|decl| is_custom(&decl) || is_unparsed(&decl))
        {
            return self.apply_plain_cascade(declarations);
        }
        // The custom properties of the element come first: the declarations that use `var()` are
        // parsed with them, and then they are like all the other declarations.
        if declarations.clone().any(|decl| is_custom(&decl)) {
            let declared = declarations.clone().filter_map(|decl| match decl {
                Declaration::Custom(custom) => Some((custom.name.as_str(), custom.value.as_str())),
                _ => None,
            });
            self.new_values.custom =
                Arc::new(super::custom::compute(&self.parent.custom, declared));
        }
        let resolved: Vec<Option<Declaration<'static>>> = declarations
            .clone()
            .filter_map(|decl| match decl {
                Declaration::Unparsed(unparsed) => Some(crate::style::parse::resolve_unparsed(
                    unparsed,
                    &self.new_values.custom,
                )),
                _ => None,
            })
            .collect();
        let mut resolved = resolved.iter();
        let cascade: Vec<&Declaration> = declarations
            .filter_map(|decl| match decl {
                Declaration::Custom(_) => None,
                Declaration::Unparsed(_) => resolved.next().and_then(Option::as_ref),
                decl => Some(decl),
            })
            .collect();
        self.apply_plain_cascade(cascade.iter().copied());
    }

    fn apply_plain_cascade<'a>(
        &mut self,
        declarations: impl Iterator<Item = &'a specified::PropertyDeclaration<'a>> + Clone,
    ) {
        let sets_font_size = |decl: &specified::PropertyDeclaration| match decl {
            specified::PropertyDeclaration::Font(
                specified::Font::FontSize(_) | specified::Font::Font(_),
            ) => true,
            specified::PropertyDeclaration::CssWide(css_wide) => {
                css_wide.resets_property("font-size")
            }
            _ => false,
        };
        let sets_flow = |decl: &specified::PropertyDeclaration| match decl {
            specified::PropertyDeclaration::Text(
                specified::Text::Direction(_) | specified::Text::WritingMode(_),
            ) => true,
            specified::PropertyDeclaration::CssWide(css_wide) => {
                css_wide.resets_property("direction") || css_wide.resets_property("writing-mode")
            }
            _ => false,
        };
        // the font size that the declarations set, as if there were no other
        let mut probe = StyleBuilder::new(self.parent.clone());
        probe.is_root = self.is_root;
        // (`vi` and `vb` in it depend on the writing mode of the element)
        for decl in declarations.clone().filter(|decl| sets_flow(decl)) {
            probe.add_declaration(decl);
        }
        // Every `font-size` declaration is relative to the parent's computed size (`em`, `%`,
        // `larger`, `smaller` and the size in the `font` shorthand), wherever it is in the
        // cascade, and only the last one counts. So start each from the parent's size, and not
        // from the one that the declaration before it has just set.
        for decl in declarations.clone().filter(|decl| sets_font_size(decl)) {
            if probe.new_values.sizing.font_size != probe.parent_font_size {
                let parent_font_size = probe.parent_font_size;
                Arc::make_mut(&mut probe.new_values.sizing).font_size = parent_font_size;
            }
            probe.add_declaration(decl);
        }
        if probe.font_size_is_math {
            use specified::PropertyDeclaration::*;
            // Resolve the depth and the selected face before lengths in em are computed.
            let sets_math_size_input = |decl: &&specified::PropertyDeclaration<'_>| match decl {
                Font(
                    specified::Font::FontFamily(_)
                    | specified::Font::FontWeight(_)
                    | specified::Font::FontStyle(_)
                    | specified::Font::Font(_),
                )
                | Math(specified::Math::MathDepth(_)) => true,
                CssWide(wide) => ["math-depth", "font-family", "font-weight", "font-style"]
                    .iter()
                    .any(|name| wide.resets_property(name)),
                _ => false,
            };
            for decl in declarations.clone().filter(sets_math_size_input) {
                probe.add_declaration(decl);
            }
            probe.font_size_is_math = true;
            probe.math_fonts = self.math_fonts.clone();
            probe.resolve_math_depth();
            probe.resolve_font_size_math();
            probe.update_root_font_size();
        }
        // The writing mode and the direction first: the logical properties are the physical ones
        // of the flow that the element ends up with, wherever its declarations are.
        for decl in declarations.clone().filter(|decl| sets_flow(decl)) {
            self.add_declaration(decl);
        }
        let sizing = &probe.new_values.sizing;
        let (font_size, root_font_size) = (sizing.font_size, sizing.root_font_size);
        let inherited = (
            self.new_values.sizing.font_size,
            self.new_values.sizing.root_font_size,
        );
        // (the sizes are copied only where they change, so that an element whose declarations
        // leave them alone keeps sharing the ones of its parent)
        let set_sizes = |sizing: &mut Arc<FontSizing>, (size, root): (PixelLength, PixelLength)| {
            if sizing.font_size != size || sizing.root_font_size != root {
                let sizing = Arc::make_mut(sizing);
                (sizing.font_size, sizing.root_font_size) = (size, root);
            }
        };
        for decl in declarations {
            let own = sets_font_size(decl);
            set_sizes(
                &mut self.new_values.sizing,
                if own {
                    inherited
                } else {
                    (font_size, root_font_size)
                },
            );
            self.add_declaration(decl);
            if own {
                set_sizes(&mut self.new_values.sizing, (font_size, root_font_size));
            }
        }
        self.font_size_is_math = false;
    }

    /// The root element is the reference of `rem`, also for its own lengths.
    fn update_root_font_size(&mut self) {
        if self.is_root && self.new_values.sizing.root_font_size != self.new_values.sizing.font_size
        {
            let font_size = self.new_values.sizing.font_size;
            Arc::make_mut(&mut self.new_values.sizing).root_font_size = font_size;
        }
    }

    /// `font-size: math`: scale the parent's font size by the change in
    /// script level between the parent and this element.
    fn resolve_font_size_math(&mut self) {
        if !self.font_size_is_math {
            return;
        }
        let depth = self.new_values.math.depth();
        if depth == self.parent_math_depth {
            return;
        }
        let (script, scriptscript) = self
            .math_fonts
            .as_ref()
            .and_then(|fonts| {
                fonts
                    .match_math_font(&self.new_values)
                    .math_script_percentages()
            })
            .unwrap_or((0.71, 0.5041));
        // As in Formel's script_scale_factor, the font supplies the scales at
        // depths 1 and 2, and other steps scale by 0.71. Divide the powers first
        // so that equal or nearby depths never divide by an underflowed scale.
        let correction = |depth| match depth {
            i32::MIN..=0 => 1.0,
            1 => script / 0.71,
            _ => scriptscript / 0.5041,
        };
        let ratio = 0.71_f32.powi(depth.saturating_sub(self.parent_math_depth)) * correction(depth)
            / correction(self.parent_math_depth);
        Arc::make_mut(&mut self.new_values.sizing).font_size = ratio * self.parent_font_size;
    }

    pub fn build(mut self) -> ComputedValues {
        self.resolve_math_depth();
        self.resolve_font_size_math();
        self.update_root_font_size();
        self.new_values.fixup();
        if self.new_values.box_.opacity < 1.0
            && matches!(self.new_values.box_.display, Display::Inline)
        {
            let appearance = Arc::make_mut(&mut self.new_values.appearance);
            appearance.inline_opacity *= self.new_values.box_.opacity;
        }
        if self.is_display_none {
            AsMut::<Box>::as_mut(&mut self.new_values).display = Display::None;
        }
        self.new_values
    }
}

impl Box {
    /// The computed values of `overflow-x` and `overflow-y` (see [`specified::Overflow::used_pair`]).
    pub fn overflow(&self) -> (specified::Overflow, specified::Overflow) {
        specified::Overflow::used_pair(self.overflow_x, self.overflow_y)
    }
}

#[derive(Debug, Clone)]
pub struct Box {
    /// The UA break at this box, as used for `<br>`.
    pub line_break: specified::LineBreak,
    pub display: specified::Display,
    pub unicode_bidi: specified::UnicodeBidi,
    pub position: PositionSpec,
    pub z_index: specified::StackLevel,
    pub vertical_align: VerticalAlign,
    pub aspect_ratio: specified::AspectRatio,
    pub box_sizing: BoxSizing,
    pub object_fit: specified::ObjectFit,
    /// Where the image of an `<img>` is in its box (default `50% 50%`).
    pub object_position: super::gradient::Position<LengthPercentage>,
    pub table_layout: TableLayout,
    /// `overflow-x` and `overflow-y` as written: see [`Box::overflow`] for the computed pair.
    pub overflow_x: specified::Overflow,
    pub overflow_y: specified::Overflow,
    /// Whether layout generated this cell around ordinary table children.
    pub anonymous_table_cell: bool,
    /// 1 is opaque, 0 is invisible. Not inherited.
    pub opacity: f32,
    /// Whether the parent of the element does not wrap its lines (`white-space: nowrap` or
    /// `pre`): the line may not break in front of or behind an `inline-block` box in it. (The
    /// breaks around an inline-level box are those of the parent, not of the box.)
    pub parent_nowrap: bool,
    /// Whether the box is floated beside the text and was inline-level before: it is in the text
    /// of a paragraph, which it is placed at the top of (see `construct::build_blocks`).
    pub inline_float: bool,
}

/// The properties of flex, grid and multi-column containers and their items, and the box
/// alignment. These properties are _not_ inherited.
#[derive(Debug, Clone)]
pub struct LayoutModes {
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: GenericSize,
    /// The position of a flex or grid item among its siblings
    pub order: i32,
    pub justify_content: ContentAlignment,
    pub align_content: ContentAlignment,
    pub justify_items: ItemAlignment,
    pub align_items: ItemAlignment,
    pub justify_self: SelfAlignment,
    pub align_self: SelfAlignment,
    /// `Auto` is the keyword `normal`.
    pub row_gap: GenericSize,
    pub column_gap: GenericSize,
    pub column_count: specified::ColumnCount,
    pub column_width: ColumnWidth,
    pub column_fill: specified::ColumnFill,
    pub column_span: specified::ColumnSpan,
    pub column_rule_width: PixelLength,
    pub column_rule_style: BorderStyle,
    pub column_rule_color: Color,
    pub grid_template_columns: TrackList,
    pub grid_template_rows: TrackList,
    pub grid_auto_columns: TrackList,
    pub grid_auto_rows: TrackList,
    pub grid_auto_flow: GridAutoFlow,
    pub grid_column_start: GridPlacement,
    pub grid_column_end: GridPlacement,
    pub grid_row_start: GridPlacement,
    pub grid_row_end: GridPlacement,
}

/// `content` and the counter properties. These properties are _not_ inherited.
#[derive(Debug, Clone)]
pub struct GeneratedContent {
    /// What replaces the content of a `::before` or `::after` pseudo-element.
    pub content: super::generated::Content,
    pub counter_reset: super::generated::CounterList,
    pub counter_increment: super::generated::CounterList,
    pub counter_set: super::generated::CounterList,
    pub string_set: super::generated::StringSet,
}

/// The transform and the shadow of a box. These properties are _not_ inherited.
#[derive(Debug, Clone)]
pub struct Effects {
    pub transform: super::transform::Transform,
    pub transform_origin: super::transform::TransformOrigin,
    /// The shadows of the box, the first on top. Not inherited.
    pub box_shadow: Vec<BoxShadow>,
}

impl Default for Box {
    fn default() -> Self {
        Box {
            line_break: Default::default(),
            display: Default::default(),
            unicode_bidi: Default::default(),
            position: Default::default(),
            z_index: Default::default(),
            vertical_align: Default::default(),
            aspect_ratio: Default::default(),
            box_sizing: Default::default(),
            object_fit: Default::default(),
            object_position: super::gradient::Position {
                x: LengthPercentage::Percentage(Percentage(0.5)),
                y: LengthPercentage::Percentage(Percentage(0.5)),
            },
            table_layout: Default::default(),
            overflow_x: Default::default(),
            overflow_y: Default::default(),
            anonymous_table_cell: false,
            opacity: 1.0,
            parent_nowrap: false,
            inline_float: false,
        }
    }
}

impl Default for LayoutModes {
    fn default() -> Self {
        LayoutModes {
            flex_direction: Default::default(),
            flex_wrap: Default::default(),
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: GenericSize::Auto,
            order: 0,
            justify_content: Default::default(),
            align_content: Default::default(),
            justify_items: Default::default(),
            align_items: Default::default(),
            justify_self: Default::default(),
            align_self: Default::default(),
            row_gap: GenericSize::Auto,
            column_gap: GenericSize::Auto,
            column_count: Default::default(),
            column_width: Default::default(),
            column_fill: Default::default(),
            column_span: Default::default(),
            // the initial width is `medium`, which only counts where there is a style
            column_rule_width: PixelLength(3.0),
            column_rule_style: BorderStyle::None,
            column_rule_color: Color::CurrentColor,
            grid_template_columns: Default::default(),
            grid_template_rows: Default::default(),
            grid_auto_columns: Default::default(),
            grid_auto_rows: Default::default(),
            grid_auto_flow: Default::default(),
            grid_column_start: Default::default(),
            grid_column_end: Default::default(),
            grid_row_start: Default::default(),
            grid_row_end: Default::default(),
        }
    }
}

impl Default for GeneratedContent {
    fn default() -> Self {
        GeneratedContent {
            content: Default::default(),
            counter_reset: Default::default(),
            counter_increment: Default::default(),
            counter_set: Default::default(),
            string_set: Default::default(),
        }
    }
}

impl Default for Effects {
    fn default() -> Self {
        Effects {
            transform: Default::default(),
            transform_origin: Default::default(),
            box_shadow: Vec::new(),
        }
    }
}

/// A computed track breadth of a grid.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Breadth {
    Auto,
    MinContent,
    MaxContent,
    Fraction(f32),
    Length(LengthPercentage),
}

impl Breadth {
    fn from_specified(spec: &specified::Breadth, style: &ComputedValues) -> Self {
        match spec {
            specified::Breadth::Auto => Breadth::Auto,
            specified::Breadth::MinContent => Breadth::MinContent,
            specified::Breadth::MaxContent => Breadth::MaxContent,
            specified::Breadth::Fraction(fr) => Breadth::Fraction(*fr),
            specified::Breadth::Length(length) => {
                Breadth::Length(LengthPercentage::from_specified(length, style))
            }
        }
    }
}

/// A computed track size of a grid.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum TrackSize {
    Breadth(Breadth),
    MinMax(Breadth, Breadth),
    FitContent(LengthPercentage),
}

impl TrackSize {
    fn from_specified(spec: &specified::TrackSize, style: &ComputedValues) -> Self {
        match spec {
            specified::TrackSize::Breadth(b) => {
                TrackSize::Breadth(Breadth::from_specified(b, style))
            }
            specified::TrackSize::MinMax(min, max) => TrackSize::MinMax(
                Breadth::from_specified(min, style),
                Breadth::from_specified(max, style),
            ),
            specified::TrackSize::FitContent(limit) => {
                TrackSize::FitContent(LengthPercentage::from_specified(limit, style))
            }
        }
    }
}

/// An entry of a computed list of track sizes of a grid.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackEntry {
    Size(TrackSize),
    /// `repeat(auto-fill | auto-fit, ...)`
    AutoRepeat {
        fit: bool,
        tracks: Vec<TrackSize>,
    },
}

/// A computed list of track sizes of a grid.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackList(pub Vec<TrackEntry>);

impl super::ComputedValue<specified::TrackList> for TrackList {
    fn from_specified(spec: &specified::TrackList, style: &ComputedValues) -> Self {
        TrackList(
            spec.0
                .iter()
                .map(|entry| match entry {
                    specified::TrackEntry::Size(size) => {
                        TrackEntry::Size(TrackSize::from_specified(size, style))
                    }
                    specified::TrackEntry::AutoRepeat { fit, tracks } => TrackEntry::AutoRepeat {
                        fit: *fit,
                        tracks: tracks
                            .iter()
                            .map(|t| TrackSize::from_specified(t, style))
                            .collect(),
                    },
                })
                .collect(),
        )
    }
}

/// The computed value of `font-weight`: a number from 1 to 1000.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct FontWeight(pub f32);

impl FontWeight {
    pub const NORMAL: FontWeight = FontWeight(400.0);
    pub const BOLD: FontWeight = FontWeight(700.0);
}

impl Default for FontWeight {
    fn default() -> Self {
        FontWeight::NORMAL
    }
}

// the weight is never NaN
impl Eq for FontWeight {}

impl std::hash::Hash for FontWeight {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state)
    }
}

/// What selects and shapes the glyphs of the text: the font description, the OpenType features
/// and the language. These properties are inherited.
#[derive(Debug, Clone)]
pub struct Font {
    pub font_family: Vec<specified::FontFamily>,
    pub font_style: FontStyle,
    pub font_weight: FontWeight,
    pub font_feature_settings: specified::FontFeatureSettings,
    pub font_kerning: specified::FontKerning,
    pub font_variant_ligatures: specified::FontVariantLigatures,
    pub font_variant_caps: specified::FontVariantCaps,
    pub font_variant_numeric: specified::FontVariantNumeric,
    pub font_variant_east_asian: specified::FontVariantEastAsian,
    pub font_variant_position: specified::FontVariantPosition,
    /// The language of the element, from the `lang` attribute. It is not a CSS property but
    /// inherited like one, so it lives in the inherited font struct.
    pub lang: Language,
}

/// The font size, the one of the root element (for `rem`) and the line height. These
/// properties are inherited.
#[derive(Debug, Clone)]
pub struct FontSizing {
    pub font_size: PixelLength,
    /// The font size of the root element, for `rem`. It is inherited like the font size.
    pub root_font_size: PixelLength,
    pub line_height: LineHeight,
}

/// The color, the opacity and the decoration of the text, and the look of list markers. These
/// properties are inherited.
#[derive(Debug, Clone)]
pub struct Appearance {
    pub color: Color,
    /// The opacity of the inline boxes that the box is in, and of the box itself if it is an
    /// inline box. It is inherited. An inline box cannot be painted as a group (its text is part
    /// of the paragraph of its block), so this is multiplied into the alpha of the colours that
    /// are painted for it.
    pub inline_opacity: f32,
    pub text_decoration: specified::TextDecoration,
    /// `text-decoration-color`: `currentcolor` is the `color` of the element that the value
    /// is inherited by.
    pub text_decoration_color: Color,
    pub text_decoration_thickness: specified::ComputedDecorationLength,
    pub text_underline_offset: specified::ComputedDecorationLength,
    pub list_style_type: specified::ListStyleType,
    pub list_style_position: specified::ListStylePosition,
    /// `visibility`, inherited: what is not visible is laid out but not painted.
    pub visibility: specified::Visibility,
}

impl Appearance {
    /// The factor for the alpha of the colours that the box paints its own text, decorations
    /// and borders with: `inline_opacity`, or 0 for a box that is not visible.
    pub fn paint_opacity(&self) -> f32 {
        if self.visibility.is_visible() {
            self.inline_opacity
        } else {
            0.0
        }
    }
}

/// The language of the content of an element (a BCP 47 language tag like `zh-Hant-TW`), or
/// unknown. It chooses glyph variants in shaping, fallback fonts and the hyphenation dictionary.
/// https://html.spec.whatwg.org/multipage/dom.html#the-lang-and-xml:lang-attributes
///
/// The tag is kept in place, in lower case, with at most [`MAX_LANGUAGE_TAG`] bytes. The bytes after
/// it are zeros, so that equal tags are equal values and tags are ordered as strings.
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Language {
    tag: [u8; MAX_LANGUAGE_TAG],
    len: u8,
}

/// The longest language tag that is kept, in bytes. A tag of a language, its extended language,
/// script, region and variant has at most 35 characters; only the extensions and private use
/// subtags can make it longer.
/// https://www.rfc-editor.org/rfc/rfc5646#section-4.4.1
pub const MAX_LANGUAGE_TAG: usize = 35;

impl Default for Language {
    fn default() -> Self {
        Language::UNKNOWN
    }
}

impl std::fmt::Debug for Language {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Language").field(&self.tag()).finish()
    }
}

impl Language {
    pub const UNKNOWN: Language = Language {
        tag: [0; MAX_LANGUAGE_TAG],
        len: 0,
    };

    /// The language of a `lang` attribute value; the empty value means that it is unknown. A tag
    /// that is longer than [`MAX_LANGUAGE_TAG`] is truncated: its last subtags are dropped, and
    /// a single-character subtag (of an extension or private use) is not left at its end.
    /// https://www.rfc-editor.org/rfc/rfc5646#section-4.4.2
    pub fn from_tag(tag: &str) -> Self {
        let mut tag = tag.trim().as_bytes();
        if tag.len() > MAX_LANGUAGE_TAG {
            // (subtags are separated by `-` or `_`, which are ASCII: the cuts are character
            // boundaries)
            let is_separator = |byte: &u8| matches!(byte, b'-' | b'_');
            let Some(end) = tag[..=MAX_LANGUAGE_TAG].iter().rposition(is_separator) else {
                // a first subtag this long is no language
                return Language::UNKNOWN;
            };
            tag = &tag[..end];
            while let Some(end) = tag.iter().rposition(is_separator) {
                if tag.len() - end - 1 > 1 {
                    break;
                }
                tag = &tag[..end];
            }
        }
        let mut language = Language::UNKNOWN;
        for (place, &byte) in language.tag.iter_mut().zip(tag) {
            *place = if byte == b'_' {
                b'-'
            } else {
                byte.to_ascii_lowercase()
            };
        }
        language.len = tag.len() as u8;
        language
    }

    /// The whole tag in lower case, if the language is known.
    pub fn tag(&self) -> Option<&str> {
        let tag = &self.tag[..usize::from(self.len)];
        std::str::from_utf8(tag).ok().filter(|tag| !tag.is_empty())
    }

    /// The primary language subtag (`zh` of `zh-Hant-TW`).
    pub fn primary(&self) -> Option<&str> {
        self.tag().and_then(|tag| tag.split('-').next())
    }

    /// The script subtag (`hant` of `zh-Hant-TW`): the 4-letter subtag after the language.
    pub fn script(&self) -> Option<&str> {
        self.subtags()
            .find(|subtag| subtag.len() == 4 && subtag.chars().all(|c| c.is_ascii_alphabetic()))
    }

    /// The region subtag (`tw` of `zh-Hant-TW`): a 2-letter or 3-digit subtag after the
    /// language.
    pub fn region(&self) -> Option<&str> {
        self.subtags().find(|subtag| {
            (subtag.len() == 2 && subtag.chars().all(|c| c.is_ascii_alphabetic()))
                || (subtag.len() == 3 && subtag.chars().all(|c| c.is_ascii_digit()))
        })
    }

    /// The subtags after the primary language subtag, up to the first singleton (extensions
    /// and private use).
    fn subtags(&self) -> impl Iterator<Item = &str> {
        self.tag()
            .into_iter()
            .flat_map(|tag| tag.split('-').skip(1))
            .take_while(|subtag| subtag.len() > 1)
    }
}

impl Default for Font {
    fn default() -> Self {
        Font {
            font_family: vec![specified::FontFamily::SansSerif],
            font_style: FontStyle::default(),
            font_weight: FontWeight::default(),
            font_feature_settings: Default::default(),
            font_kerning: Default::default(),
            font_variant_ligatures: Default::default(),
            font_variant_caps: Default::default(),
            font_variant_numeric: Default::default(),
            font_variant_east_asian: Default::default(),
            font_variant_position: Default::default(),
            lang: Language::default(),
        }
    }
}

impl Default for FontSizing {
    fn default() -> Self {
        FontSizing {
            font_size: PixelLength::from_pt(12.0),
            root_font_size: PixelLength::from_pt(12.0),
            line_height: LineHeight::default(),
        }
    }
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance {
            color: opaque(0, 0, 0),
            inline_opacity: 1.0,
            text_decoration: Default::default(),
            text_decoration_color: Color::CurrentColor,
            text_decoration_thickness: specified::ComputedDecorationLength::Auto,
            text_underline_offset: specified::ComputedDecorationLength::Auto,
            list_style_type: Default::default(),
            list_style_position: Default::default(),
            visibility: Default::default(),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Text {
    pub white_space: specified::WhiteSpace,
    pub text_indent: LengthPercentage,
    pub text_align: specified::TextAlign,
    pub hyphens: specified::Hyphens,
    pub overflow_wrap: specified::OverflowWrap,
    pub word_break: specified::WordBreak,
    pub hyphenate_limit_chars: specified::HyphenateLimitChars,
    pub hyphenate_limit_last: specified::HyphenateLimitLast,
    pub hyphenate_character: specified::HyphenateCharacter,
    pub hanging_punctuation: specified::HangingPunctuation,
    pub text_spacing_trim: specified::TextSpacingTrim,
    /// The extra space after every character; `normal` is 0.
    pub letter_spacing: PixelLength,
    /// The extra space at every word separator (a space, for one); `normal` is 0.
    pub word_spacing: PixelLength,
    pub text_transform: specified::TextTransform,
    pub direction: specified::Direction,
    pub writing_mode: specified::WritingMode,
    pub text_orientation: specified::TextOrientation,
    pub border_spacing: BorderSpacing,
    pub border_collapse: specified::BorderCollapse,
    pub quotes: super::generated::Quotes,
}

impl ComputedValue<specified::NormalOrQuantity> for PixelLength {
    fn from_specified(spec: &specified::NormalOrQuantity, style: &ComputedValues) -> Self {
        match spec {
            specified::NormalOrQuantity::Normal => PixelLength(0.0),
            specified::NormalOrQuantity::Calc(calc) => calc.to_px(style),
            specified::NormalOrQuantity::Quantity(q) => {
                PixelLength::from_val_unit(q.value, q.unit, FontSizes::of(style))
            }
        }
    }
}

/// The computed value of `border-spacing`.
#[derive(Debug, Default, Copy, Clone, PartialEq)]
pub struct BorderSpacing {
    pub horizontal: PixelLength,
    pub vertical: PixelLength,
}

impl ComputedValue<specified::BorderSpacing> for BorderSpacing {
    fn from_specified(spec: &specified::BorderSpacing, style: &ComputedValues) -> Self {
        BorderSpacing {
            horizontal: spec.horizontal.to_px(style),
            vertical: spec.vertical.to_px(style),
        }
    }
}

/// One shadow of `box-shadow`, in pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct BoxShadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

#[derive(Debug, Clone)]
pub struct Background {
    pub background_color: Color,
    /// The images from top to bottom, painted above `background_color`.
    pub background_image: Vec<super::gradient::ComputedImage>,
    /// The blend mode of each image, repeated if there are fewer than images.
    pub background_blend_mode: Vec<super::specified::BlendMode>,
    /// Like `background_blend_mode`, the lists of the following properties are repeated if
    /// there are fewer values than images.
    pub background_size: Vec<super::background::ComputedSize>,
    pub background_position: Vec<super::gradient::Position<LengthPercentage>>,
    pub background_repeat: Vec<super::background::Repeat>,
    /// The box that the colour and each image are clipped to.
    pub background_clip: Vec<super::specified::BackgroundBox>,
    /// The box that the images are positioned in.
    pub background_origin: Vec<super::specified::BackgroundBox>,
}

impl Default for Background {
    fn default() -> Self {
        Background {
            background_color: Color::Rgba(cssparser_color::RgbaLegacy::new(0, 0, 0, 0.0)),
            background_image: Vec::new(),
            background_blend_mode: vec![super::specified::BlendMode::Normal],
            background_size: vec![Default::default()],
            background_position: vec![super::gradient::Position {
                x: LengthPercentage::Percentage(Percentage(0.0)),
                y: LengthPercentage::Percentage(Percentage(0.0)),
            }],
            background_repeat: vec![Default::default()],
            background_clip: vec![Default::default()],
            background_origin: vec![super::specified::BackgroundBox::PaddingBox],
        }
    }
}

/// The computed value of `size` in `@page`.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub enum PageSize {
    #[default]
    Auto,
    Dimensions {
        width: PixelLength,
        height: PixelLength,
    },
    /// Turn the default page size to the orientation.
    Orientation { landscape: bool },
}

impl ComputedValue<specified::PageSize> for PageSize {
    fn from_specified(spec: &specified::PageSize, style: &ComputedValues) -> Self {
        let px = |q: specified::Quantity| {
            PixelLength::from_val_unit(q.value, q.unit, FontSizes::of(style))
        };
        match *spec {
            specified::PageSize::Auto => PageSize::Auto,
            specified::PageSize::Lengths(width, height) => PageSize::Dimensions {
                width: px(width),
                height: height.map_or(px(width), px),
            },
            specified::PageSize::Keywords {
                name: None,
                landscape,
            } => PageSize::Orientation {
                landscape: landscape.unwrap_or(false),
            },
            specified::PageSize::Keywords {
                name: Some(name),
                landscape,
            } => {
                let (width, height, unit) = name.dimensions();
                let (width, height) = (
                    PixelLength::from_val_unit(width, unit, FontSizes::of(style)),
                    PixelLength::from_val_unit(height, unit, FontSizes::of(style)),
                );
                if landscape == Some(true) {
                    PageSize::Dimensions {
                        width: height,
                        height: width,
                    }
                } else {
                    PageSize::Dimensions { width, height }
                }
            }
        }
    }
}

/// The computed value of `page`: the name of the page, if any. `auto` is the name of the parent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageName(pub Option<std::sync::Arc<str>>);

impl ComputedValue<specified::PageName> for PageName {
    fn from_specified(spec: &specified::PageName, style: &ComputedValues) -> Self {
        match &spec.0 {
            Some(name) => PageName(Some(name.clone())),
            // the declarations are applied to a style that has the inherited values of the
            // parent
            None => style.page.page.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Page {
    pub size: PageSize,
    /// The name of the page: `auto` is the name of the parent, so the used value is inherited.
    pub page: PageName,
    pub widows: usize,
    pub orphans: usize,
    /// How many lines more or fewer than the best breaking a paragraph may have.
    pub looseness: usize,
    pub break_after: Break,
    pub break_before: Break,
    pub break_inside: BreakInside,
    /// The entry of the element in the outline of the PDF (none of these is inherited).
    pub bookmark_level: BookmarkLevel,
    pub bookmark_label: BookmarkLabel,
    pub bookmark_state: BookmarkState,
    /// Not inherited.
    pub float: Float,
    pub float_reference: FloatReference,
    pub clear: Clear,
    pub footnote_policy: FootnotePolicy,
}

impl Default for Page {
    fn default() -> Self {
        Page {
            size: PageSize::Auto,
            page: Default::default(),
            widows: 2,
            orphans: 2,
            looseness: 0,
            break_after: Break::Auto,
            break_before: Break::Auto,
            break_inside: BreakInside::Auto,
            bookmark_level: BookmarkLevel::None,
            bookmark_label: BookmarkLabel::default(),
            bookmark_state: BookmarkState::Open,
            float: Float::None,
            float_reference: FloatReference::Column,
            clear: Clear::None,
            footnote_policy: FootnotePolicy::Auto,
        }
    }
}

impl Page {
    /// The values a child starts from: widows, orphans, looseness and the used value of `page`
    /// are inherited, the page break properties and the others are not. The child shares the
    /// struct of the parent when that has no other values.
    fn inherited(parent: &Arc<Page>) -> Arc<Page> {
        let initial = Page::default();
        // (every field is named, so that a new one has to be sorted in here)
        let Page {
            size,
            page: _,
            widows: _,
            orphans: _,
            looseness: _,
            break_after,
            break_before,
            break_inside,
            bookmark_level,
            bookmark_label,
            bookmark_state,
            float,
            float_reference,
            clear,
            footnote_policy,
        } = &**parent;
        if *size == initial.size
            && *break_after == initial.break_after
            && *break_before == initial.break_before
            && *break_inside == initial.break_inside
            && *bookmark_level == initial.bookmark_level
            && *bookmark_label == initial.bookmark_label
            && *bookmark_state == initial.bookmark_state
            && *float == initial.float
            && *float_reference == initial.float_reference
            && *clear == initial.clear
            && *footnote_policy == initial.footnote_policy
        {
            return parent.clone();
        }
        Arc::new(Page {
            page: parent.page.clone(),
            widows: parent.widows,
            orphans: parent.orphans,
            looseness: parent.looseness,
            ..initial
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct Math {
    pub math_variant: MathFamily,
    pub form: MathOperatorForm,
    pub operator_is_stretchy: AutoBool,
    pub math_style: MathStyle,
    /// Always `MathDepth::Absolute` once the style has been built.
    pub math_depth: MathDepth,
    pub math_shift: MathShift,
}

impl Math {
    /// The resolved `math-depth`.
    pub fn depth(&self) -> i32 {
        match self.math_depth {
            MathDepth::Absolute(n) => n,
            // Only observable while a style is still being built.
            MathDepth::AutoAdd | MathDepth::Add(_) => 0,
        }
    }

    /// The values a child starts from: the inherited properties of `parent`, the others initial.
    /// `math-depth` is inherited; it stays unresolved until `build()` so that `auto-add` and
    /// `add()` are relative to the parent's depth. The child shares the struct of the parent
    /// when that has no other values.
    fn inherited(parent: &Arc<Math>) -> Arc<Math> {
        let initial = Math::default();
        // (every field is named, so that a new one has to be sorted in here)
        let Math {
            math_variant,
            form,
            operator_is_stretchy,
            math_style: _,
            math_depth,
            math_shift: _,
        } = &**parent;
        if *math_variant == initial.math_variant
            && *form == initial.form
            && *operator_is_stretchy == initial.operator_is_stretchy
            && *math_depth == MathDepth::Absolute(parent.depth())
        {
            return parent.clone();
        }
        Arc::new(Math {
            math_style: parent.math_style,
            math_shift: parent.math_shift,
            math_depth: MathDepth::Absolute(parent.depth()),
            ..initial
        })
    }
}

/// The computed `vertical-align`: a length is resolved against the font size, a percentage stays
/// one, because it refers to the `line-height` of the box.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub enum VerticalAlign {
    #[default]
    Baseline,
    Sub,
    Super,
    TextTop,
    TextBottom,
    Middle,
    Top,
    Bottom,
    /// Raises the box by this much
    LengthPercentage(LengthPercentage),
}

impl ComputedValue<specified::VerticalAlign> for VerticalAlign {
    fn from_specified(
        value: &specified::VerticalAlign,
        style: &super::computed::ComputedValues,
    ) -> Self {
        match value {
            specified::VerticalAlign::QuantityOrPercentage(qp) => {
                VerticalAlign::LengthPercentage(LengthPercentage::from_specified(qp, style))
            }
            specified::VerticalAlign::Baseline => VerticalAlign::Baseline,
            specified::VerticalAlign::Sub => VerticalAlign::Sub,
            specified::VerticalAlign::Super => VerticalAlign::Super,
            specified::VerticalAlign::TextTop => VerticalAlign::TextTop,
            specified::VerticalAlign::TextBottom => VerticalAlign::TextBottom,
            specified::VerticalAlign::Middle => VerticalAlign::Middle,
            specified::VerticalAlign::Top => VerticalAlign::Top,
            specified::VerticalAlign::Bottom => VerticalAlign::Bottom,
        }
    }
}

#[derive(Debug, Clone)]
pub enum LineHeight {
    Normal,
    LengthPercentage(LengthPercentage),
}

impl Default for LineHeight {
    fn default() -> Self {
        LineHeight::Normal
    }
}

impl ComputedValue<specified::LineHeight> for LineHeight {
    fn from_specified(lh: &specified::LineHeight, style: &super::computed::ComputedValues) -> Self {
        match lh {
            specified::LineHeight::Normal => LineHeight::Normal,
            specified::LineHeight::QuantityOrPercentage(qp) => {
                let length = LengthPercentage::from_specified(qp, style);
                LineHeight::LengthPercentage(length.absolute(style.sizing.font_size).into())
            }
            specified::LineHeight::Number(num) => {
                LineHeight::LengthPercentage(LengthPercentage::Percentage(Percentage(*num)))
            }
        }
    }
}

#[cfg(test)]
mod math_depth_tests {
    use super::*;
    use crate::style::parse::PropertyDeclarationBlock;

    fn child(parent: &ComputedValues, css: &str) -> ComputedValues {
        let mut builder = StyleBuilder::new(parent.clone());
        for decl in PropertyDeclarationBlock::parse_inline(css).declarations() {
            builder.add_declaration(decl);
        }
        builder.build()
    }

    fn root(css: &str) -> ComputedValues {
        child(&ComputedValues::default(), css)
    }

    #[test]
    fn depth_is_inherited_and_relative() {
        let a = root("math-depth: 2");
        assert_eq!(a.math.depth(), 2);
        let b = child(&a, "");
        assert_eq!(b.math.depth(), 2);
        assert_eq!(child(&b, "math-depth: add(1)").math.depth(), 3);
        assert_eq!(child(&b, "math-depth: add(-1)").math.depth(), 1);
        assert_eq!(child(&b, "math-depth: 0").math.depth(), 0);
    }

    #[test]
    fn repeated_declarations_do_not_accumulate() {
        let p = root("math-depth: 1");
        assert_eq!(
            child(&p, "math-depth: add(1); math-depth: add(1)")
                .math
                .depth(),
            2
        );
    }

    #[test]
    fn auto_add_uses_inherited_math_style() {
        // inherited math-style is `display` (normal): no change
        let display = root("math-style: normal");
        assert_eq!(child(&display, "math-depth: auto-add").math.depth(), 0);
        // inherited math-style is `inline` (compact): +1
        let compact = root("math-style: compact");
        assert_eq!(child(&compact, "math-depth: auto-add").math.depth(), 1);
        // the element's own math-style must not influence its own auto-add,
        // regardless of declaration order
        assert_eq!(
            child(&display, "math-style: compact; math-depth: auto-add")
                .math
                .depth(),
            0
        );
        assert_eq!(
            child(&compact, "math-depth: auto-add; math-style: normal")
                .math
                .depth(),
            1
        );
    }

    #[test]
    fn text_properties_are_inherited() {
        let parent = root(
            "white-space: pre; text-indent: 12px; text-align: center; hyphens: auto; border-spacing: 3px 4px",
        );
        let child = child(&parent, "");

        assert_eq!(child.text.white_space, parent.text.white_space);
        assert_eq!(child.text.text_indent, parent.text.text_indent);
        assert_eq!(child.text.text_align, parent.text.text_align);
        assert_eq!(child.text.hyphens, parent.text.hyphens);
        assert_eq!(child.text.border_spacing, parent.text.border_spacing);
    }

    #[test]
    fn letter_spacing_is_inherited_as_a_length() {
        let parent = root("font-size: 20px; letter-spacing: 0.5em");
        assert_eq!(parent.text.letter_spacing, PixelLength(10.0));
        // the computed length is inherited, not the em
        let grandchild = child(&parent, "font-size: 40px");
        assert_eq!(grandchild.text.letter_spacing, PixelLength(10.0));
        let reset = child(&parent, "letter-spacing: normal");
        assert_eq!(reset.text.letter_spacing, PixelLength(0.0));
    }

    #[test]
    fn font_size_math_scales_with_depth() {
        let base = root("font-size: 100px");
        let size = |s: &ComputedValues| s.sizing.font_size.to_px();
        let d1 = child(&base, "math-depth: add(1); font-size: math");
        assert!((size(&d1) - 71.0).abs() < 1e-3);
        // The default script-script scale is 0.71 squared.
        let d2 = child(&d1, "math-depth: add(1); font-size: math");
        assert_eq!(size(&d2), PixelLength::from_px(50.41).to_px());
        // same depth: unchanged; declaration order does not matter
        let same = child(&d2, "font-size: math");
        assert!((size(&same) - size(&d2)).abs() < 1e-3);
        let reordered = child(&base, "font-size: math; math-depth: add(1)");
        assert!((size(&reordered) - 71.0).abs() < 1e-3);
        // going back up restores the size
        let back = child(&d1, "math-depth: 0; font-size: math");
        assert!((size(&back) - 100.0).abs() < 1e-3);
        // an explicit font-size after `math` wins
        let explicit = child(&base, "font-size: math; font-size: 10px; math-depth: 2");
        assert!((size(&explicit) - 10.0).abs() < 1e-3);
    }
}

#[cfg(test)]
mod language_tests {
    use super::Language;

    #[test]
    fn tags_are_split_into_their_subtags() {
        let lang = Language::from_tag(" zh-Hant-TW ");
        assert_eq!(lang.tag(), Some("zh-hant-tw"));
        assert_eq!(lang.primary(), Some("zh"));
        assert_eq!(lang.script(), Some("hant"));
        assert_eq!(lang.region(), Some("tw"));

        let lang = Language::from_tag("es-419");
        assert_eq!(lang.script(), None);
        assert_eq!(lang.region(), Some("419"));

        let lang = Language::from_tag("en_GB");
        assert_eq!(lang.region(), Some("gb"));

        // subtags after an extension are not the script or region
        let lang = Language::from_tag("de-x-test");
        assert_eq!(lang.primary(), Some("de"));
        assert_eq!(lang.script(), None);
        assert_eq!(lang.region(), None);
    }

    #[test]
    fn long_tags_lose_their_last_subtags() {
        // 35 bytes are kept whole
        let tag = "de-ch-1996-x-abcdefgh-ijklmnop-qrst";
        assert_eq!(tag.len(), super::MAX_LANGUAGE_TAG);
        assert_eq!(Language::from_tag(tag).tag(), Some(tag));
        // a subtag that does not fit is dropped, and a singleton is not left at the end
        assert_eq!(
            Language::from_tag("zh-Hant-TW-x-private-subtags-that-are-long").tag(),
            Some("zh-hant-tw-x-private-subtags-that")
        );
        assert_eq!(
            Language::from_tag("sl-rozaj-biske-1994-u-ca-gregory-nu-latn").tag(),
            Some("sl-rozaj-biske-1994-u-ca-gregory-nu")
        );
        assert_eq!(
            Language::from_tag("en-US-variant1-variant2-variant3-x-somethinglong").tag(),
            Some("en-us-variant1-variant2-variant3")
        );
        let lang = Language::from_tag("de-DE-1996-u-co-phonebk-x-extremely-long-private-tag");
        assert_eq!(lang.primary(), Some("de"));
        assert_eq!(lang.region(), Some("de"));
        // a first subtag that is too long is no language
        assert_eq!(Language::from_tag(&"a".repeat(40)), Language::UNKNOWN);
    }

    #[test]
    fn tags_are_ordered_as_strings() {
        let tags = ["", "de", "de-ch", "de-x-a", "en", "en-gb"];
        let languages: Vec<_> = tags.iter().map(|tag| Language::from_tag(tag)).collect();
        assert!(languages.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn the_empty_tag_is_an_unknown_language() {
        let lang = Language::from_tag("");
        assert_eq!(lang, Language::default());
        assert_eq!(lang.primary(), None);
    }
}

#[cfg(test)]
mod css_wide_tests {
    use super::*;
    use crate::style::parse::PropertyDeclarationBlock;

    fn child(parent: &ComputedValues, css: &str) -> ComputedValues {
        let mut builder = StyleBuilder::new(parent.clone());
        for decl in PropertyDeclarationBlock::parse_inline(css).declarations() {
            builder.add_declaration(decl);
        }
        builder.build()
    }

    #[test]
    fn inherit_copies_the_value_of_the_parent_even_for_non_inherited_properties() {
        let parent = child(&ComputedValues::default(), "width: 10px; margin-left: 7px");
        let c = child(&parent, "");
        assert!(matches!(c.position.width, GenericSize::Auto));
        let c = child(&parent, "width: inherit; margin: inherit");
        assert!(!matches!(c.position.width, GenericSize::Auto));
        assert!(!matches!(c.margin.margin_left, GenericSize::Auto));
        assert!(!matches!(c.margin.margin_left, GenericSize::Auto));
    }

    #[test]
    fn font_shorthand_with_a_keyword_resets_the_font_properties() {
        let parent = child(&ComputedValues::default(), "font-weight: normal");
        // a user agent style makes the element bold, the author style undoes it
        let c = child(&parent, "font-weight: bold; font: inherit");
        assert_eq!(c.font.font_weight, FontWeight::NORMAL);
        let c = child(&parent, "font-weight: bold; font: initial");
        assert_eq!(c.font.font_weight, FontWeight::NORMAL);
        // later declarations still win
        let c = child(&parent, "font: inherit; font-weight: bold");
        assert_eq!(c.font.font_weight, FontWeight::BOLD);
    }

    #[test]
    fn initial_and_unset() {
        let parent = child(&ComputedValues::default(), "font-weight: bold; width: 10px");
        assert_eq!(child(&parent, "").font.font_weight, FontWeight::BOLD);
        assert_eq!(
            child(&parent, "font-weight: initial").font.font_weight,
            FontWeight::NORMAL
        );
        // font-weight is inherited, width is not
        assert_eq!(
            child(&parent, "font-weight: unset").font.font_weight,
            FontWeight::BOLD
        );
        assert!(matches!(
            child(&parent, "width: unset").position.width,
            GenericSize::Auto
        ));
    }

    #[test]
    fn later_keywords_win_and_unknown_properties_are_ignored() {
        let parent = child(&ComputedValues::default(), "font-weight: bold");
        let c = child(&parent, "font-weight: normal; font-weight: inherit");
        assert_eq!(c.font.font_weight, FontWeight::BOLD);
        child(&parent, "bogus: inherit");
    }

    fn weight(parent: &ComputedValues, css: &str) -> f32 {
        child(parent, css).font.font_weight.0
    }

    #[test]
    fn numeric_font_weights() {
        let root = ComputedValues::default();
        assert_eq!(weight(&root, "font-weight: 100"), 100.0);
        assert_eq!(weight(&root, "font-weight: 650"), 650.0);
        assert_eq!(weight(&root, "font-weight: 1"), 1.0);
        assert_eq!(weight(&root, "font-weight: 1000"), 1000.0);
        assert_eq!(weight(&root, "font-weight: 450.5"), 450.5);
        assert_eq!(weight(&root, "font-weight: normal"), 400.0);
        assert_eq!(weight(&root, "font-weight: bold"), 700.0);
        // values outside of 1 to 1000 are invalid and the declaration is ignored
        let parent = child(&root, "font-weight: 300");
        assert_eq!(weight(&parent, "font-weight: 0"), 300.0);
        assert_eq!(weight(&parent, "font-weight: 1001"), 300.0);
        assert_eq!(weight(&parent, "font-weight: -100"), 300.0);
        assert_eq!(weight(&parent, "font-weight: semibold"), 300.0);
    }

    #[test]
    fn relative_font_weights() {
        let root = ComputedValues::default();
        let at = |w: &str| child(&root, &format!("font-weight: {w}"));
        // https://www.w3.org/TR/css-fonts-4/#relative-weights
        for (parent, bolder, lighter) in [
            (100.0, 400.0, 100.0),
            (300.0, 400.0, 100.0),
            (400.0, 700.0, 100.0),
            (500.0, 700.0, 100.0),
            (600.0, 900.0, 400.0),
            (700.0, 900.0, 400.0),
            (800.0, 900.0, 700.0),
            (900.0, 900.0, 700.0),
        ] {
            let p = at(&parent.to_string());
            assert_eq!(
                weight(&p, "font-weight: bolder"),
                bolder,
                "bolder than {parent}"
            );
            assert_eq!(
                weight(&p, "font-weight: lighter"),
                lighter,
                "lighter than {parent}"
            );
        }
        // the steps follow the inherited weight
        let bold = at("bold");
        let bolder = child(&bold, "font-weight: bolder");
        assert_eq!(weight(&bolder, ""), 900.0);
    }

    #[test]
    fn font_shorthand_sets_all_the_font_properties() {
        use super::super::specified::{FontFamily, FontStyle};
        let root = ComputedValues::default();
        let c = child(&root, "font: italic bold 20px/1.5 \"Helvetica\", serif");
        assert_eq!(c.font.font_style, FontStyle::Italic);
        assert_eq!(c.font.font_weight, FontWeight::BOLD);
        assert_eq!(c.sizing.font_size, PixelLength(20.0));
        assert!(
            matches!(c.sizing.line_height, LineHeight::LengthPercentage(LengthPercentage::Percentage(Percentage(n))) if n == 1.5)
        );
        assert_eq!(
            c.font.font_family,
            [FontFamily::Named("Helvetica".into()), FontFamily::Serif]
        );
        // numeric weights and the order of the optional values
        let c = child(&root, "font: 300 oblique 10px monospace");
        assert_eq!(c.font.font_weight, FontWeight(300.0));
        assert_eq!(c.font.font_style, FontStyle::Oblique);
        assert_eq!(c.font.font_family, [FontFamily::Monospace]);
        // `normal`, small-caps and stretch keywords are accepted
        let c = child(&root, "font: normal small-caps condensed bold 12px serif");
        assert_eq!(c.font.font_weight, FontWeight::BOLD);
    }

    fn root(css: &str) -> ComputedValues {
        child(&ComputedValues::default(), css)
    }

    fn features(style: &ComputedValues) -> Vec<(String, u32)> {
        super::super::font_features::Features::of(&style.font)
            .into_iter()
            .map(|(tag, value)| (String::from_utf8(tag.to_vec()).unwrap(), value))
            .collect()
    }

    fn feature(tag: &str, value: u32) -> (String, u32) {
        (tag.to_string(), value)
    }

    #[test]
    fn the_font_features_are_inherited() {
        let parent = root(
            "font-variant-caps: small-caps; font-feature-settings: \"ss01\"; font-kerning: none",
        );
        let c = child(&parent, "font-variant-numeric: oldstyle-nums");
        assert_eq!(
            features(&c),
            [
                feature("kern", 0),
                feature("smcp", 1),
                feature("onum", 1),
                feature("ss01", 1)
            ]
        );
        assert!(features(&ComputedValues::default()).is_empty());
    }

    #[test]
    fn font_feature_settings_override_the_variant_properties() {
        let c = root(
            "font-feature-settings: \"smcp\" 0, \"liga\"; font-variant-caps: small-caps; font-variant-ligatures: none",
        );
        let list = features(&c);
        // the properties come before the settings, whatever their order in the style sheet
        assert_eq!(list.last(), Some(&feature("liga", 1)));
        let smcp: Vec<_> = list.iter().filter(|(tag, _)| tag == "smcp").collect();
        assert_eq!(smcp, [&feature("smcp", 1), &feature("smcp", 0)]);
    }

    #[test]
    fn the_font_variant_shorthand_sets_and_resets_its_longhands() {
        let c = root(
            "font-variant-numeric: tabular-nums; font-variant: small-caps no-common-ligatures",
        );
        assert_eq!(
            features(&c),
            [feature("liga", 0), feature("clig", 0), feature("smcp", 1)]
        );
        let c = root("font-variant: none");
        assert_eq!(
            features(&c),
            [
                feature("liga", 0),
                feature("clig", 0),
                feature("dlig", 0),
                feature("hlig", 0),
                feature("calt", 0)
            ]
        );
        // the shorthand does not touch the other properties
        let c = root("font-feature-settings: \"ss02\"; font-variant: normal");
        assert_eq!(features(&c), [feature("ss02", 1)]);
        let c = child(&root("font-variant: small-caps"), "font-variant: inherit");
        assert_eq!(features(&c), [feature("smcp", 1)]);
        let c = child(&root("font-variant: small-caps"), "font-variant: initial");
        assert!(features(&c).is_empty());
    }

    #[test]
    fn the_font_shorthand_resets_the_features_and_takes_small_caps() {
        let parent = root(
            "font-variant-numeric: tabular-nums; font-feature-settings: \"ss01\"; font-kerning: none",
        );
        assert!(features(&child(&parent, "font: 12px serif")).is_empty());
        let c = child(&parent, "font: small-caps 12px serif");
        assert_eq!(features(&c), [feature("smcp", 1)]);
    }

    #[test]
    fn invalid_feature_declarations_are_ignored() {
        let c = root(
            "font-variant-caps: small-caps; font-variant-caps: sideways; font-feature-settings: liga",
        );
        assert_eq!(features(&c), [feature("smcp", 1)]);
    }

    #[test]
    fn font_shorthand_resets_what_it_leaves_out() {
        let parent = child(
            &ComputedValues::default(),
            "font-weight: bold; font-style: italic; line-height: 2",
        );
        // the parent values are inherited, the shorthand sets all of them
        let c = child(&parent, "font: 10px serif");
        assert_eq!(c.font.font_weight, FontWeight::NORMAL);
        assert_eq!(
            c.font.font_style,
            super::super::specified::FontStyle::Normal
        );
        assert!(matches!(c.sizing.line_height, LineHeight::Normal));
        // the longhands that follow win
        let c = child(&parent, "font: 10px serif; font-weight: 600");
        assert_eq!(c.font.font_weight, FontWeight(600.0));
        // and the shorthand wins over the longhands before it
        let c = child(&parent, "font-weight: 600; font: 10px serif");
        assert_eq!(c.font.font_weight, FontWeight::NORMAL);
    }

    #[test]
    fn font_shorthand_needs_size_and_family() {
        let parent = child(
            &ComputedValues::default(),
            "font-weight: 600; font-size: 20px",
        );
        for css in [
            "font: bold",
            "font: 12px",
            "font: bold serif",
            "font: 12px/ serif",
            "font: 1500 12px serif",
        ] {
            let c = child(&parent, css);
            assert_eq!(c.font.font_weight, FontWeight(600.0), "{css}");
            assert_eq!(c.sizing.font_size, PixelLength(20.0), "{css}");
        }
    }

    #[test]
    fn font_family_names_can_be_unquoted_words() {
        use super::super::specified::FontFamily;
        let root = ComputedValues::default();
        let c = child(
            &root,
            "font-family: Times New Roman, 'Foo Bar', Sans-Serif, Monospace",
        );
        assert_eq!(
            c.font.font_family,
            [
                FontFamily::Named("Times New Roman".into()),
                FontFamily::Named("Foo Bar".into()),
                FontFamily::SansSerif,
                FontFamily::Monospace,
            ]
        );
        let c = child(&root, "font: 14px Courier New");
        assert_eq!(
            c.font.font_family,
            [FontFamily::Named("Courier New".into())]
        );
        assert_eq!(c.sizing.font_size, PixelLength(14.0));
    }

    #[test]
    fn inherited_text_is_shared_and_ua_breaks_stay_on_their_box() {
        let mut builder = StyleBuilder::default();
        for decl in PropertyDeclarationBlock::parse_inline("white-space: pre").declarations() {
            builder.add_declaration(decl);
        }
        builder.add_declaration(&specified::PropertyDeclaration::Box(
            specified::Box::LineBreak(specified::LineBreak::Force),
        ));
        let parent = builder.build();
        let inherited = child(&parent, "");
        assert!(Arc::ptr_eq(&parent.text, &inherited.text));
        assert_eq!(parent.box_.line_break, specified::LineBreak::Force);
        assert_eq!(inherited.box_.line_break, specified::LineBreak::Normal);

        let overridden = child(&parent, "white-space: normal");
        assert!(!Arc::ptr_eq(&parent.text, &overridden.text));
        assert_eq!(inherited.text.white_space, specified::WhiteSpace::Pre);
        assert_eq!(overridden.text.white_space, specified::WhiteSpace::Normal);
    }

    #[test]
    fn elements_share_the_structs_their_declarations_leave_alone() {
        let parent = child(
            &ComputedValues::default(),
            "font-size: 20px; widows: 3; math-depth: 2",
        );
        let c = child(&parent, "display: block; margin-left: 1em");
        assert!(Arc::ptr_eq(&parent.font, &c.font));
        assert!(Arc::ptr_eq(&parent.page, &c.page));
        assert!(Arc::ptr_eq(&parent.math, &c.math));
        assert_eq!(margin_left(&c), PixelLength(20.0));
        assert_eq!(c.math.depth(), 2);
        // two siblings without position declarations share the initial struct
        assert!(Arc::ptr_eq(
            &child(&parent, "").position,
            &child(&parent, "display: block").position
        ));
        assert_eq!(
            child(&parent, "").position.border_top_width,
            PixelLength(3.0)
        );

        // a font size in em is still relative to the parent
        let c = child(&parent, "font-size: 1.5em; margin-left: 1em");
        assert_eq!(c.sizing.font_size, PixelLength(30.0));
        assert_eq!(margin_left(&c), PixelLength(30.0));
    }

    fn margin_left(style: &ComputedValues) -> PixelLength {
        match &style.margin.margin_left {
            GenericSize::LengthPercentage(length) => length.absolute(PixelLength(0.0)),
            other => panic!("not a length: {other:?}"),
        }
    }

    #[test]
    fn non_inherited_page_and_math_values_do_not_reach_the_children() {
        let parent = child(
            &ComputedValues::default(),
            "break-before: page; widows: 3; math-depth: 2",
        );
        let c = child(&parent, "");
        assert!(!Arc::ptr_eq(&parent.page, &c.page));
        assert_eq!(c.page.break_before, Break::default());
        assert_eq!(c.page.widows, 3);
        assert_eq!(c.math.depth(), 2);
        let mut operator = parent.clone();
        Arc::make_mut(&mut operator.math).form = MathOperatorForm::Prefix;
        let c = child(&operator, "");
        assert!(!Arc::ptr_eq(&operator.math, &c.math));
        assert_eq!(c.math.form, MathOperatorForm::Auto);
        assert_eq!(c.math.depth(), 2);
    }
}

#[cfg(test)]
mod pixel_length_tests {
    use super::PixelLength as Px;

    #[test]
    fn rounds_to_signed_sixteenths() {
        assert_eq!(std::mem::size_of::<Px>(), 4);
        assert_eq!(Px::from_px(1.03), Px::ONE);
        assert_eq!(Px::from_px(1.03125).to_subpixels(), 17);
        assert_eq!(Px::from_px(-1.03125).to_subpixels(), -17);
        assert_eq!(Px::from_subpixels(17).to_px(), 1.0625);
    }

    #[test]
    fn scales_and_saturates_in_subpixels() {
        let length = Px::from_subpixels(3);
        assert_eq!(length / 2, Px::from_subpixels(2));
        assert_eq!(-length * 0.5, Px::from_subpixels(-2));
        assert_eq!(
            Px::from_subpixels(1).scale_ratio(1000, 1000),
            Px::from_subpixels(1)
        );
        let max = Px::from_subpixels(i32::MAX);
        assert_eq!(max + Px::ONE, max);
        assert_eq!(max * 2.0, max);
    }
}
