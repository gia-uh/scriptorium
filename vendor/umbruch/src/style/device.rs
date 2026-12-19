use super::properties::computed::PixelLength;

#[derive(Debug, Copy, Clone)]
pub struct Device {
    pub width: PixelLength,
    pub height: PixelLength,
}

impl Device {
    /// The size of an A4 page (210 x 297 mm) in CSS pixels: the page size of a document that does
    /// not set one with `size`, unless the caller asks for another.
    pub const A4: (f32, f32) = (210.0 / 25.4 * 96.0, 297.0 / 25.4 * 96.0);
}
